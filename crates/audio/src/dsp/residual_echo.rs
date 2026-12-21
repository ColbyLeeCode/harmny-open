//! Render-aware residual echo suppression after adaptive cancellation.
//!
//! Suppresses remaining signal strongly correlated with the current render
//! reference (speaker-to-mic howl on laptops with built-in speakers).

use super::RenderAnalysis;
use crate::codec::FRAME_SIZE;

/// Render-aware residual echo suppressor used after adaptive cancellation.
///
/// When ref (playback) decays to silence after double-talk, we ramp gain to 1.0
/// quickly to avoid lingering partial suppression that can cause periodic
/// artifacts (heartbeat/crackling) when capture is room noise.
pub(super) struct ResidualEchoSuppressor {
    pub(super) reference: Vec<f32>,
    current_gain: f32,
    /// Frames since ref had significant energy. Used to quickly restore passthrough
    /// after double-talk ends and ref goes silent.
    ref_silent_frames: u32,
    /// Last measured echo metrics (for debug/metrics).
    last_metrics: EchoMetrics,
}

impl ResidualEchoSuppressor {
    pub(super) fn new() -> Self {
        Self {
            reference: vec![0.0; FRAME_SIZE],
            current_gain: 1.0,
            ref_silent_frames: 0,
            last_metrics: EchoMetrics {
                capture_rms: 0.0,
                reference_rms: 0.0,
                coherence: 0.0,
            },
        }
    }

    pub(super) fn update_reference(&mut self, reference: &[f32]) {
        debug_assert_eq!(reference.len(), FRAME_SIZE);
        self.reference.copy_from_slice(reference);
    }

    pub(super) fn render_analysis(&self, frame: &[f32]) -> RenderAnalysis {
        EchoMetrics::measure(frame, &self.reference).into()
    }

    pub(super) fn suppress(&mut self, frame: &mut [f32]) {
        debug_assert_eq!(frame.len(), FRAME_SIZE);

        let metrics = EchoMetrics::measure(frame, &self.reference);
        self.last_metrics = metrics;

        if metrics.reference_rms < 0.003 {
            self.ref_silent_frames = self.ref_silent_frames.saturating_add(1);
        } else {
            self.ref_silent_frames = 0;
        }

        let desired_gain = metrics.desired_gain();

        // When ref has been silent for several frames (post double-talk), ramp to
        // passthrough quickly to avoid gain pumping or periodic artifacts from
        // lingering partial suppression with noisy capture.
        let smoothing = if self.ref_silent_frames >= 3 {
            0.25
        } else if desired_gain < self.current_gain {
            0.35
        } else {
            0.08
        };

        self.current_gain += smoothing * (desired_gain - self.current_gain);

        for sample in frame.iter_mut() {
            *sample *= self.current_gain;
        }
    }

    pub(super) fn metrics(&self) -> crate::metrics::ResidualEchoMetrics {
        crate::metrics::ResidualEchoMetrics {
            current_gain: self.current_gain,
            ref_rms: self.last_metrics.reference_rms,
            capture_rms: self.last_metrics.capture_rms,
            coherence: self.last_metrics.coherence,
            ref_silent_frames: self.ref_silent_frames,
        }
    }
}

#[derive(Clone, Copy)]
struct EchoMetrics {
    capture_rms: f32,
    reference_rms: f32,
    coherence: f32,
}

impl EchoMetrics {
    fn measure(capture: &[f32], reference: &[f32]) -> Self {
        let capture_power: f32 = capture.iter().map(|s| s * s).sum();
        let reference_power: f32 = reference.iter().map(|s| s * s).sum();
        let dot: f32 = capture.iter().zip(reference).map(|(c, r)| c * r).sum();

        let capture_rms = (capture_power / capture.len() as f32).sqrt();
        let reference_rms = (reference_power / reference.len() as f32).sqrt();
        let coherence = if capture_power > 1e-8 && reference_power > 1e-8 {
            dot.abs() / (capture_power * reference_power).sqrt()
        } else {
            0.0
        };

        Self {
            capture_rms,
            reference_rms,
            coherence,
        }
    }

    fn desired_gain(self) -> f32 {
        if self.reference_rms < 0.003 || self.capture_rms < 0.002 {
            return 1.0;
        }

        let echo_dominant = self.is_echo_dominant();
        if self.coherence >= 0.92 && echo_dominant {
            return 0.05;
        }
        if self.coherence >= 0.82 && self.capture_rms <= self.reference_rms * 2.4 {
            return 0.12;
        }
        if self.coherence >= 0.68 && self.capture_rms <= self.reference_rms * 3.0 {
            return 0.30;
        }
        if self.coherence >= 0.55 && echo_dominant {
            return 0.55;
        }

        1.0
    }

    fn is_echo_dominant(self) -> bool {
        self.coherence >= 0.82 && self.capture_rms <= self.reference_rms * 1.8
    }
}

impl From<EchoMetrics> for RenderAnalysis {
    fn from(value: EchoMetrics) -> Self {
        Self {
            capture_rms: value.capture_rms,
            reference_rms: value.reference_rms,
            coherence: value.coherence,
        }
    }
}
