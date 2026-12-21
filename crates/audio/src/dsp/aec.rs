//! Acoustic Echo Cancellation using PBFDAF.
//!
//! Partitioned Block Frequency Domain Adaptive Filter with overlap-save
//! convolution and per-bin NLMS updates. O(N log N) per frame.

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::codec::FRAME_SIZE;

const AEC_BLOCK: usize = FRAME_SIZE;
const AEC_FFT: usize = AEC_BLOCK * 2;

/// Capture RMS above which we consider near-end speech (double-talk).
const AEC_DOUBLE_TALK_RMS: f32 = 0.005;
/// Coherence below this with ref_active + high capture = double-talk (freeze).
const AEC_DOUBLE_TALK_MAX_COHERENCE: f32 = 0.75;
/// Output magnitude above which we consider the filter diverged.
const AEC_DIVERGENCE_THRESHOLD: f32 = 2.0;

/// Acoustic Echo Cancellation using PBFDAF.
///
/// Freezes adaptation during double-talk (low coherence) to prevent divergence.
/// Resets the filter if output is anomalous (NaN, Inf, or extreme values).
pub(crate) struct AcousticEchoCanceller {
    fft_forward: Arc<dyn Fft<f32>>,
    fft_inverse: Arc<dyn Fft<f32>>,
    filter_flat: Vec<Complex<f32>>,
    input_flat: Vec<Complex<f32>>,
    input_head: usize,
    input_count: usize,
    power_spec: Vec<f32>,
    prev_ref_tail: Vec<f32>,
    num_parts: usize,
    mu: f32,
    delta: f32,
    power_alpha: f32,
    ref_active: bool,
    constraint_idx: usize,
    buf_a: Vec<Complex<f32>>,
    buf_b: Vec<Complex<f32>>,
    buf_c: Vec<Complex<f32>>,
}

impl AcousticEchoCanceller {
    pub(crate) fn new(num_partitions: usize) -> Self {
        let np = num_partitions.max(1);
        let mut planner = FftPlanner::new();
        let fft_forward = planner.plan_fft_forward(AEC_FFT);
        let fft_inverse = planner.plan_fft_inverse(AEC_FFT);
        let zero_block = || vec![Complex::new(0.0, 0.0); AEC_FFT];

        Self {
            fft_forward,
            fft_inverse,
            filter_flat: vec![Complex::new(0.0, 0.0); np * AEC_FFT],
            input_flat: vec![Complex::new(0.0, 0.0); np * AEC_FFT],
            input_head: 0,
            input_count: 0,
            power_spec: vec![0.0; AEC_FFT],
            prev_ref_tail: vec![0.0; AEC_BLOCK],
            num_parts: np,
            mu: 0.3,
            delta: 1e-2,
            power_alpha: 0.85,
            ref_active: false,
            constraint_idx: 0,
            buf_a: zero_block(),
            buf_b: zero_block(),
            buf_c: zero_block(),
        }
    }

    #[inline(always)]
    fn input_slot(&self, k: usize) -> usize {
        (self.input_head + self.num_parts - 1 - k) % self.num_parts
    }

    pub(crate) fn feed_reference(&mut self, samples: &[f32]) {
        debug_assert_eq!(samples.len(), AEC_BLOCK);

        let ref_energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / AEC_BLOCK as f32;
        self.ref_active = ref_energy > 1e-8;

        for (i, &s) in self.prev_ref_tail.iter().enumerate() {
            self.buf_a[i] = Complex::new(s, 0.0);
        }
        for (i, &s) in samples.iter().enumerate() {
            self.buf_a[AEC_BLOCK + i] = Complex::new(s, 0.0);
        }

        self.buf_b.copy_from_slice(&self.buf_a);
        self.fft_forward.process(&mut self.buf_b);

        let offset = self.input_head * AEC_FFT;
        self.input_flat[offset..offset + AEC_FFT].copy_from_slice(&self.buf_b);
        self.input_head = (self.input_head + 1) % self.num_parts;
        if self.input_count < self.num_parts {
            self.input_count += 1;
        }

        if self.ref_active {
            let alpha = self.power_alpha;
            for (i, p) in self.power_spec.iter_mut().enumerate() {
                *p = alpha * *p + (1.0 - alpha) * self.buf_b[i].norm_sqr();
            }
        }

        self.prev_ref_tail.copy_from_slice(samples);
    }

    pub(crate) fn cancel(&mut self, frame: &mut [f32], coherence: f32) {
        debug_assert_eq!(frame.len(), AEC_BLOCK);
        let k_active = self.input_count.min(self.num_parts);

        let capture_rms: f32 = (frame.iter().map(|s| s * s).sum::<f32>() / AEC_BLOCK as f32).sqrt();
        let double_talk = self.ref_active
            && capture_rms > AEC_DOUBLE_TALK_RMS
            && coherence < AEC_DOUBLE_TALK_MAX_COHERENCE;

        let mut orig = [0.0f32; AEC_BLOCK];
        orig.copy_from_slice(frame);

        for c in self.buf_a.iter_mut() {
            *c = Complex::ZERO;
        }
        for k in 0..k_active {
            let fo = k * AEC_FFT;
            let io = self.input_slot(k) * AEC_FFT;
            for i in 0..AEC_FFT {
                self.buf_a[i] += self.filter_flat[fo + i] * self.input_flat[io + i];
            }
        }

        self.buf_b.copy_from_slice(&self.buf_a);
        self.fft_inverse.process(&mut self.buf_b);
        let inv_n = 1.0 / AEC_FFT as f32;

        for i in 0..AEC_BLOCK {
            self.buf_a[i] = Complex::ZERO;
        }
        for i in 0..AEC_BLOCK {
            let echo_est = self.buf_b[AEC_BLOCK + i].re * inv_n;
            let error = frame[i] - echo_est;
            frame[i] = error;
            self.buf_a[AEC_BLOCK + i] = Complex::new(error, 0.0);
        }

        let diverged = !frame.iter().all(|s| s.is_finite())
            || frame.iter().any(|s| s.abs() > AEC_DIVERGENCE_THRESHOLD);
        if diverged {
            frame.copy_from_slice(&orig);
            self.reset();
            return;
        }

        if self.ref_active && !double_talk {
            self.buf_c.copy_from_slice(&self.buf_a);
            self.fft_forward.process(&mut self.buf_c);

            for k in 0..k_active {
                let fo = k * AEC_FFT;
                let io = self.input_slot(k) * AEC_FFT;
                for i in 0..AEC_FFT {
                    let grad = self.buf_c[i] * self.input_flat[io + i].conj();
                    let norm = self.mu / (self.power_spec[i] + self.delta);
                    self.filter_flat[fo + i] += Complex::new(norm, 0.0) * grad;
                }
            }

            if k_active > 0 {
                let ci = self.constraint_idx % k_active;
                self.constrain_partition(ci);
                self.constraint_idx = (self.constraint_idx + 1) % self.num_parts;
            }
        }
    }

    pub(crate) fn reset(&mut self) {
        for c in &mut self.filter_flat {
            *c = Complex::new(0.0, 0.0);
        }
        for p in &mut self.power_spec {
            *p = 0.0;
        }
    }

    fn constrain_partition(&mut self, k: usize) {
        let fo = k * AEC_FFT;
        self.buf_a
            .copy_from_slice(&self.filter_flat[fo..fo + AEC_FFT]);
        self.fft_inverse.process(&mut self.buf_a);

        let inv_n = 1.0 / AEC_FFT as f32;
        for i in 0..AEC_BLOCK {
            self.buf_a[i] = Complex::new(self.buf_a[i].re * inv_n, 0.0);
        }
        for i in AEC_BLOCK..AEC_FFT {
            self.buf_a[i] = Complex::ZERO;
        }

        self.filter_flat[fo..fo + AEC_FFT].copy_from_slice(&self.buf_a);
        self.fft_forward
            .process(&mut self.filter_flat[fo..fo + AEC_FFT]);
    }
}
