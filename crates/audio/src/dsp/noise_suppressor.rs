//! FFT-based spectral noise suppression using per-bin Wiener filtering.
//!
//! Replaces the old time-domain scalar-gain NS with a proper STFT-domain
//! suppressor. Each frequency bin gets its own noise PSD estimate and its
//! own Wiener gain, so narrowband noise (fans, hum, buzz) is removed without
//! touching speech-dominant bins.
//!
//! Algorithm:
//!   1. Overlap-add STFT (Hann window, 2048-pt FFT, 960-sample hop)
//!   2. Per-bin noise PSD tracking via minimum statistics
//!   3. Decision-directed a priori SNR estimation (Ephraim-Malah)
//!   4. Wiener gain with temporal smoothing to prevent musical noise
//!   5. Hard noise gate: bins below threshold are zeroed (eliminates residual hiss)
//!   6. Overlap-add synthesis producing exactly FRAME_SIZE output samples

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::codec::FRAME_SIZE;

const FFT_SIZE: usize = 2048;
const NUM_BINS: usize = FFT_SIZE / 2 + 1; // 1025 unique bins
const OVERLAP: usize = FFT_SIZE - FRAME_SIZE; // 1088 samples of overlap

/// Minimum statistics window length in frames (~1.5 s at 20 ms/frame).
const MIN_STAT_WINDOW: usize = 75;

/// Decision-directed smoothing coefficient for a priori SNR.
const ALPHA_DD: f32 = 0.92;

/// Temporal gain smoothing coefficient (per bin, per frame).
const GAIN_SMOOTH_COEFF: f32 = 0.5;

/// Noise PSD smoothing coefficient for running power estimate.
const NOISE_SMOOTH_ALPHA: f32 = 0.92;

/// Bias correction for minimum statistics (Hann window, D≈1.5).
const MIN_STAT_BIAS: f32 = 1.5;

/// Initial convergence period: first N frames use aggressive averaging.
const INIT_FRAMES: usize = 10;

/// Hard noise gate: bins with smoothed gain below this are zeroed entirely,
/// eliminating the low-level hiss that a non-zero gain floor would pass.
const NOISE_GATE_THRESHOLD: f32 = 0.008;

/// FFT-based spectral noise suppressor with per-bin Wiener filtering.
pub(crate) struct NoiseSuppressor {
    fft_forward: Arc<dyn Fft<f32>>,
    fft_inverse: Arc<dyn Fft<f32>>,

    /// Last OVERLAP input samples for analysis window overlap.
    input_tail: Vec<f32>,
    /// Output accumulator for overlap-add synthesis (FFT_SIZE samples).
    output_accum: Vec<f32>,
    /// Pre-computed Hann window (FFT_SIZE).
    window: Vec<f32>,
    /// COLA normalization factor per output sample within one hop (FRAME_SIZE).
    cola_norm: Vec<f32>,

    /// Smoothed power spectrum |X(k)|² per bin.
    smooth_power: Vec<f32>,
    /// Per-bin noise PSD estimate.
    noise_psd: Vec<f32>,
    /// Ring buffer of smoothed power spectra for minimum tracking.
    power_history: Vec<Vec<f32>>,
    /// Write index into power_history ring.
    history_idx: usize,
    /// Running minimum across the history window.
    running_min: Vec<f32>,

    /// Previous frame's Wiener gains (for decision-directed SNR).
    prev_gain: Vec<f32>,
    /// Temporally smoothed output gains.
    smooth_gain: Vec<f32>,

    /// Frames processed so far (for initial convergence logic).
    frame_count: usize,

    /// Suppression strength (0.0–1.0).
    pub(crate) strength: f32,

    // Scratch buffers (avoid per-frame allocation).
    fft_buf: Vec<Complex<f32>>,
}

impl NoiseSuppressor {
    pub(crate) fn new(strength: f32) -> Self {
        let mut planner = FftPlanner::new();
        let fft_forward = planner.plan_fft_forward(FFT_SIZE);
        let fft_inverse = planner.plan_fft_inverse(FFT_SIZE);

        let window = build_hann_window();
        let cola_norm = build_cola_norm(&window);

        let power_history = vec![vec![0.0; NUM_BINS]; MIN_STAT_WINDOW];

        Self {
            fft_forward,
            fft_inverse,
            input_tail: vec![0.0; OVERLAP],
            output_accum: vec![0.0; FFT_SIZE],
            window,
            cola_norm,
            smooth_power: vec![0.0; NUM_BINS],
            noise_psd: vec![1e-8; NUM_BINS],
            power_history,
            history_idx: 0,
            running_min: vec![f32::MAX; NUM_BINS],
            prev_gain: vec![1.0; NUM_BINS],
            smooth_gain: vec![1.0; NUM_BINS],
            frame_count: 0,
            strength,
            fft_buf: vec![Complex::new(0.0, 0.0); FFT_SIZE],
        }
    }

    pub(crate) fn suppress(&mut self, frame: &mut [f32]) {
        debug_assert_eq!(frame.len(), FRAME_SIZE);

        if self.strength <= 0.0 {
            return;
        }

        self.build_windowed_fft_input(frame);
        self.forward_fft();

        let bin_powers = compute_bin_powers(&self.fft_buf);
        self.update_noise_estimate(&bin_powers);

        let (gain_floor, oversub) = strength_params(self.strength);
        let gains = self.compute_wiener_gains(&bin_powers, gain_floor, oversub);
        self.smooth_gains_temporal(&gains);
        self.apply_noise_gate();
        self.apply_spectral_gains();

        self.inverse_fft_and_overlap_add(frame);

        self.frame_count = self.frame_count.saturating_add(1);
    }

    pub(crate) fn metrics(&self) -> crate::metrics::NoiseSuppressorMetrics {
        let (avg_noise, avg_signal) = self.avg_levels();
        let snr = if avg_noise > 1e-12 {
            avg_signal / avg_noise
        } else {
            0.0
        };
        let mean_gain = self.smooth_gain.iter().sum::<f32>() / NUM_BINS as f32;
        let active = self.smooth_gain.iter().filter(|g| **g > 0.5).count() as u32;

        crate::metrics::NoiseSuppressorMetrics {
            noise_floor: avg_noise,
            signal_level: avg_signal,
            snr,
            effective_gain: mean_gain,
            strength: self.strength,
            active_bins: active,
        }
    }

    // ── STFT analysis ──────────────────────────────────────────────────────

    fn build_windowed_fft_input(&mut self, frame: &[f32]) {
        // Analysis block: [input_tail (OVERLAP) | frame (FRAME_SIZE)] = FFT_SIZE samples
        // Apply Hann window and load into fft_buf as real values.
        for (i, &t) in self.input_tail.iter().enumerate() {
            self.fft_buf[i] = Complex::new(t * self.window[i], 0.0);
        }
        for (i, &s) in frame.iter().enumerate() {
            let j = OVERLAP + i;
            self.fft_buf[j] = Complex::new(s * self.window[j], 0.0);
        }

        // Advance input tail: keep last OVERLAP samples of the combined block.
        // Since OVERLAP > FRAME_SIZE, the tail is [old_tail[FRAME_SIZE..] | frame].
        let keep = OVERLAP - FRAME_SIZE;
        self.input_tail.copy_within(FRAME_SIZE.., 0);
        self.input_tail[keep..].copy_from_slice(frame);
    }

    fn forward_fft(&mut self) {
        self.fft_forward.process(&mut self.fft_buf);
    }

    // ── Noise estimation (minimum statistics) ──────────────────────────────

    fn update_noise_estimate(&mut self, bin_powers: &[f32]) {
        let alpha = if self.frame_count < INIT_FRAMES {
            0.5
        } else {
            NOISE_SMOOTH_ALPHA
        };

        for k in 0..NUM_BINS {
            self.smooth_power[k] = alpha * self.smooth_power[k] + (1.0 - alpha) * bin_powers[k];
        }

        self.power_history[self.history_idx].copy_from_slice(&self.smooth_power[..NUM_BINS]);
        self.history_idx = (self.history_idx + 1) % MIN_STAT_WINDOW;

        self.update_running_min();
        self.apply_noise_floor();
    }

    fn update_running_min(&mut self) {
        let window_len = if self.frame_count < MIN_STAT_WINDOW {
            self.frame_count + 1
        } else {
            MIN_STAT_WINDOW
        };

        for k in 0..NUM_BINS {
            let mut min_val = f32::MAX;
            for i in 0..window_len {
                let v = self.power_history[i][k];
                if v < min_val {
                    min_val = v;
                }
            }
            self.running_min[k] = min_val;
        }
    }

    fn apply_noise_floor(&mut self) {
        for k in 0..NUM_BINS {
            let biased_min = self.running_min[k] * MIN_STAT_BIAS;
            if self.frame_count < INIT_FRAMES {
                self.noise_psd[k] = self.smooth_power[k];
            } else {
                self.noise_psd[k] = biased_min;
            }
            if self.noise_psd[k] < 1e-10 {
                self.noise_psd[k] = 1e-10;
            }
        }
    }

    // ── Wiener gain computation ────────────────────────────────────────────

    fn compute_wiener_gains(&self, bin_powers: &[f32], gain_floor: f32, oversub: f32) -> Vec<f32> {
        let mut gains = vec![1.0; NUM_BINS];
        for k in 0..NUM_BINS {
            let noise = self.noise_psd[k] * oversub;
            let post_snr = bin_powers[k] / noise.max(1e-10);
            let prior_dd = ALPHA_DD * self.prev_gain[k] * self.prev_gain[k] * self.smooth_power[k]
                / noise.max(1e-10);
            let prior_inst = (post_snr - 1.0).max(0.0);
            let xi = prior_dd + (1.0 - ALPHA_DD) * prior_inst;

            let g = xi / (xi + 1.0);
            gains[k] = g.max(gain_floor);
        }
        gains
    }

    fn smooth_gains_temporal(&mut self, gains: &[f32]) {
        for k in 0..NUM_BINS {
            self.smooth_gain[k] =
                GAIN_SMOOTH_COEFF * self.smooth_gain[k] + (1.0 - GAIN_SMOOTH_COEFF) * gains[k];
            self.prev_gain[k] = self.smooth_gain[k];
        }
    }

    fn apply_noise_gate(&mut self) {
        for k in 0..NUM_BINS {
            if self.smooth_gain[k] < NOISE_GATE_THRESHOLD {
                self.smooth_gain[k] = 0.0;
            }
        }
    }

    fn apply_spectral_gains(&mut self) {
        for k in 0..NUM_BINS {
            self.fft_buf[k] *= self.smooth_gain[k];
        }
        // Mirror conjugate bins for real-valued IFFT.
        for k in 1..NUM_BINS - 1 {
            self.fft_buf[FFT_SIZE - k] = self.fft_buf[k].conj();
        }
    }

    // ── IFFT + overlap-add synthesis ───────────────────────────────────────

    fn inverse_fft_and_overlap_add(&mut self, frame: &mut [f32]) {
        self.fft_inverse.process(&mut self.fft_buf);

        let inv_n = 1.0 / FFT_SIZE as f32;
        // Add synthesis-windowed IFFT output to accumulator.
        for i in 0..FFT_SIZE {
            self.output_accum[i] += self.fft_buf[i].re * inv_n * self.window[i];
        }

        // Read first FRAME_SIZE samples, normalized by COLA factor.
        for (i, s) in frame.iter_mut().enumerate() {
            let norm = self.cola_norm[i];
            *s = if norm > 1e-6 {
                self.output_accum[i] / norm
            } else {
                self.output_accum[i]
            };
        }

        // Shift accumulator left by FRAME_SIZE, zero the freed tail.
        self.output_accum.copy_within(FRAME_SIZE.., 0);
        let tail_start = FFT_SIZE - FRAME_SIZE;
        for v in &mut self.output_accum[tail_start..] {
            *v = 0.0;
        }
    }

    // ── Helpers ────────────────────────────────────────────────────────────

    fn avg_levels(&self) -> (f32, f32) {
        let avg_noise = self.noise_psd.iter().sum::<f32>() / NUM_BINS as f32;
        let avg_signal = self.smooth_power.iter().sum::<f32>() / NUM_BINS as f32;
        (avg_noise.sqrt(), avg_signal.sqrt())
    }
}

// ── Pure helper functions ────────────────────────────────────────────────────

fn compute_bin_powers(spectrum: &[Complex<f32>]) -> Vec<f32> {
    spectrum[..NUM_BINS].iter().map(|c| c.norm_sqr()).collect()
}

/// Map strength 0–1 to (gain_floor, oversubtraction_factor).
fn strength_params(strength: f32) -> (f32, f32) {
    let s = strength.clamp(0.0, 1.0);
    let gain_floor = 1.0 - s * 0.995; // s=0 → 1.0, s=1 → 0.005
    let oversub = 1.0 + s * 2.0; // s=0 → 1.0, s=1 → 3.0
    (gain_floor, oversub)
}

/// Build a Hann window of length FFT_SIZE.
fn build_hann_window() -> Vec<f32> {
    (0..FFT_SIZE)
        .map(|n| {
            let phase = 2.0 * std::f32::consts::PI * n as f32 / FFT_SIZE as f32;
            0.5 * (1.0 - phase.cos())
        })
        .collect()
}

/// Compute COLA normalization for Hann-squared overlap-add.
///
/// With FFT_SIZE=2048 and hop=FRAME_SIZE=960, each output sample within a
/// hop receives contributions from up to 3 overlapping frames via the
/// output accumulator. The normalization factor is the sum of w[j]² over
/// all frame offsets j that map to each output position.
fn build_cola_norm(window: &[f32]) -> Vec<f32> {
    let mut cola = vec![0.0f32; FRAME_SIZE];
    for i in 0..FRAME_SIZE {
        // Current frame: accumulator position i, window index i.
        cola[i] += window[i] * window[i];

        // Previous frame (shifted once): window index i + FRAME_SIZE.
        let j1 = i + FRAME_SIZE;
        if j1 < FFT_SIZE {
            cola[i] += window[j1] * window[j1];
        }

        // Two frames ago (shifted twice): window index i + 2*FRAME_SIZE.
        let j2 = i + 2 * FRAME_SIZE;
        if j2 < FFT_SIZE {
            cola[i] += window[j2] * window[j2];
        }
    }
    cola
}
