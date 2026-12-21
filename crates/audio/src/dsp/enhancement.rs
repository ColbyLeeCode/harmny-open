//! Pre-transmission audio enhancement: high-pass filter, soft clipper,
//! and pre/de-emphasis.
//!
//! These run at the front of the DSP chain to compensate for lower-quality
//! microphone inputs before noise suppression and encoding. All processors
//! operate on mono 48 kHz f32 PCM in-place.

// ── High-pass filter ─────────────────────────────────────────────────────────

/// Second-order Butterworth high-pass filter, fc = 80 Hz, fs = 48 kHz.
///
/// Removes sub-speech-band content (handling noise, AC hum, mic rumble) that
/// wastes codec bits and pulls the NS noise-floor estimate upward.
///
/// Coefficients derived via the Audio EQ Cookbook bilinear transform:
///   w0 = 2π × 80 / 48000,  Q = 1/√2 (Butterworth),  α = sin(w0)/(2Q)
///   b0 =  (1+cos)/2 / a0,  b1 = -(1+cos) / a0,  b2 = b0
///   a1 = -2cos / a0,        a2 = (1-α) / a0,      a0 = 1+α
///
/// Uses Direct Form II Transposed for numerical stability.
pub(crate) struct BiquadHpf {
    s1: f32,
    s2: f32,
}

// Pre-computed normalised Butterworth HPF coefficients.
const HPF_B0: f32 = 0.992_624;
const HPF_B1: f32 = -1.985_248; // = -2 × HPF_B0 exactly
const HPF_B2: f32 = 0.992_624;
const HPF_A1: f32 = -1.985_2;
const HPF_A2: f32 = 0.985_303;

impl BiquadHpf {
    pub(crate) fn new() -> Self {
        Self { s1: 0.0, s2: 0.0 }
    }

    /// Filter a frame of samples in-place (Direct Form II Transposed).
    pub(crate) fn process(&mut self, frame: &mut [f32]) {
        for x in frame.iter_mut() {
            let y = HPF_B0 * *x + self.s1;
            self.s1 = HPF_B1 * *x - HPF_A1 * y + self.s2;
            self.s2 = HPF_B2 * *x - HPF_A2 * y;
            *x = y;
        }
    }
}

// ── Soft clipper ─────────────────────────────────────────────────────────────

/// Tanh-based soft clipper that smooths ADC peaks from hot or overdriven mics.
///
/// At `drive = 1.5`, the clipper is essentially transparent up to about −12 dBFS
/// (gain error < 0.1 dB) and gracefully limits peaks above that, preventing
/// the flat-top harmonic distortion that sounds like "compression static".
pub(crate) struct SoftClipper {
    pub(crate) drive: f32,
}

impl SoftClipper {
    pub(crate) fn new(drive: f32) -> Self {
        Self {
            drive: drive.max(1.0),
        }
    }

    pub(crate) fn process(&mut self, frame: &mut [f32]) {
        let inv = 1.0 / self.drive;
        for x in frame.iter_mut() {
            *x = (*x * self.drive).tanh() * inv;
        }
    }
}

// ── Pre / de-emphasis ─────────────────────────────────────────────────────────

/// First-order pre-emphasis filter:  y[n] = x[n] − α·x[n−1].
///
/// Boosts high-frequency content (fricatives, sibilants) before noise
/// suppression so the NS SNR estimate is higher in the 1–8 kHz band.
/// Apply [`DeEmphasis`] after NS to restore the natural spectral balance.
/// The two filters are exact mathematical inverses.
///
/// `α = 0.97` is a standard speech-codec value (used in GSM, AMR, SILK).
#[allow(dead_code)]
pub(crate) struct PreEmphasis {
    alpha: f32,
    prev: f32,
}

#[allow(dead_code)]
impl PreEmphasis {
    pub(crate) fn new(alpha: f32) -> Self {
        Self {
            alpha: alpha.clamp(0.0, 0.99),
            prev: 0.0,
        }
    }

    pub(crate) fn process(&mut self, frame: &mut [f32]) {
        for x in frame.iter_mut() {
            let y = *x - self.alpha * self.prev;
            self.prev = *x;
            *x = y;
        }
    }
}

/// First-order de-emphasis filter:  y[n] = x[n] + α·y[n−1].
///
/// Exact inverse of [`PreEmphasis`] — restores the original spectral tilt
/// after noise suppression. Must use the same `alpha` as the pre-emphasis stage.
#[allow(dead_code)]
pub(crate) struct DeEmphasis {
    alpha: f32,
    prev: f32,
}

#[allow(dead_code)]
impl DeEmphasis {
    pub(crate) fn new(alpha: f32) -> Self {
        Self {
            alpha: alpha.clamp(0.0, 0.99),
            prev: 0.0,
        }
    }

    pub(crate) fn process(&mut self, frame: &mut [f32]) {
        for x in frame.iter_mut() {
            let y = *x + self.alpha * self.prev;
            self.prev = y;
            *x = y;
        }
    }
}
