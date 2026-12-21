//! RMS-based automatic gain control.
//!
//! Measures the average energy of each frame and applies a smoothly-varying
//! gain to bring it toward the target level. Includes attack/release
//! dynamics so sudden loud sounds don't clip and quiet speech is boosted
//! gradually.

use crate::utils::block_rms;

/// RMS-based automatic gain control.
pub(crate) struct AutomaticGainControl {
    pub(crate) target_level: f32,
    current_gain: f32,
    last_input_rms: f32,
    /// Maximum gain to prevent amplifying silence/noise.
    max_gain: f32,
    /// Attack time constant (fast: loud signal → reduce gain quickly).
    attack_coeff: f32,
    /// Release time constant (slow: quiet signal → increase gain slowly).
    release_coeff: f32,
}

/// Near-silence RMS threshold. Below this, AGC decays gain toward unity
/// instead of boosting — prevents amplifying NS residuals between words.
const SILENCE_THRESHOLD: f32 = 0.004;

/// Rate at which gain decays toward 1.0 during near-silence (per frame).
/// 0.93 ≈ 280 ms time constant at 20 ms frames — fast enough that gain
/// settles before the 360 ms VAD hold tail finishes transmitting.
const SILENCE_DECAY: f32 = 0.93;

impl AutomaticGainControl {
    pub(crate) fn new(target_level: f32) -> Self {
        Self {
            target_level,
            current_gain: 1.0,
            last_input_rms: 0.0,
            max_gain: 4.0,
            attack_coeff: 0.1,
            release_coeff: 0.015,
        }
    }

    pub(crate) fn adjust(&mut self, frame: &mut [f32]) {
        let rms = block_rms(frame);
        self.last_input_rms = rms;

        if rms < SILENCE_THRESHOLD {
            self.decay_toward_unity();
            self.apply_gain(frame);
            return;
        }

        let desired_gain = (self.target_level / rms).clamp(0.1, self.max_gain);
        let coeff = if desired_gain < self.current_gain {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.current_gain += coeff * (desired_gain - self.current_gain);
        self.apply_gain(frame);
    }

    fn decay_toward_unity(&mut self) {
        self.current_gain = SILENCE_DECAY * self.current_gain + (1.0 - SILENCE_DECAY) * 1.0;
    }

    fn apply_gain(&self, frame: &mut [f32]) {
        for s in frame.iter_mut() {
            *s = (*s * self.current_gain).clamp(-1.0, 1.0);
        }
    }

    pub(crate) fn metrics(&self) -> crate::metrics::AgcMetrics {
        crate::metrics::AgcMetrics {
            current_gain: self.current_gain,
            target_level: self.target_level,
            input_rms: self.last_input_rms,
        }
    }
}
