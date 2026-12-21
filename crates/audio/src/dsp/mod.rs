//! Audio DSP pipeline: enhancement, AEC, noise suppression, and AGC.
//!
//! All processing operates on mono 48 kHz f32 PCM in 20 ms frames (960 samples).
//!
//! Pipeline order (capture path):
//!   HPF → Soft Clip → AEC → NS (spectral Wiener) → AGC
//!
//! The enhancement stages (HPF, soft clip) compensate for lower-quality
//! microphone inputs. The spectral NS operates in the frequency domain
//! with per-bin Wiener filtering, so pre/de-emphasis is no longer needed.
//!
//! The AEC uses a Partitioned Block Frequency Domain Adaptive Filter (PBFDAF)
//! with overlap-save convolution and per-bin NLMS updates. O(N log N) per frame.

use std::sync::{Arc, Mutex};

use crate::codec::FRAME_SIZE;
use crate::metrics::UnitMetricsSnapshot;

mod aec;
mod agc;
mod enhancement;
mod noise_suppressor;
mod ref_buffer;
mod residual_echo;

pub(crate) use aec::AcousticEchoCanceller;
pub(crate) use agc::AutomaticGainControl;
pub(crate) use enhancement::{BiquadHpf, SoftClipper};
pub(crate) use noise_suppressor::NoiseSuppressor;
pub use ref_buffer::{ReferenceRingBuffer, REF_BUF_CAPACITY};
use residual_echo::ResidualEchoSuppressor;

// ─── Configuration ──────────────────────────────────────────────────────────

/// DSP pipeline configuration.
#[derive(Debug, Clone)]
pub struct DspConfig {
    pub aec_enabled: bool,
    /// Echo tail length in milliseconds. Longer tails handle more reverberant
    /// rooms but use more memory. Must be a multiple of 20. Default 200.
    pub aec_echo_tail_ms: u32,
    pub noise_suppression_enabled: bool,
    pub agc_enabled: bool,
    /// Target RMS level for AGC (0.0–1.0). Default 0.1.
    pub agc_target_level: f32,
    /// Noise suppression strength (0.0–1.0). Higher = more aggressive. Default 0.85.
    pub noise_suppression_strength: f32,
    /// High-pass filter at 80 Hz. Removes rumble, handling noise, and AC hum.
    pub hpf_enabled: bool,
    /// Tanh soft clipper drive (1.0 = off, 1.5 = default). Smooths ADC peaks
    /// from overdriven or cheap microphones before NS estimation.
    pub soft_clip_drive: f32,
    /// Pre/de-emphasis alpha (0.0 = disabled, 0.97 = default). Boosts HF
    /// content before NS to improve fricative SNR, then restores spectrum after.
    pub pre_emphasis_alpha: f32,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self {
            aec_enabled: false,
            aec_echo_tail_ms: 200,
            noise_suppression_enabled: true,
            agc_enabled: true,
            agc_target_level: 0.10,
            noise_suppression_strength: 0.85,
            hpf_enabled: true,
            soft_clip_drive: 1.5,
            pre_emphasis_alpha: 0.97,
        }
    }
}

// ─── Analysis types ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureAnalysis {
    pub current_render: RenderAnalysis,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderAnalysis {
    pub capture_rms: f32,
    pub reference_rms: f32,
    pub coherence: f32,
}

// ─── DSP Pipeline ───────────────────────────────────────────────────────────

/// Full audio DSP pipeline: enhancement → AEC → NS → AGC.
///
/// The AEC component needs a reference signal (what the speakers are playing)
/// fed via [`DspPipeline::feed_reference`].
pub struct DspPipeline {
    hpf: BiquadHpf,
    clipper: SoftClipper,
    aec: AcousticEchoCanceller,
    residual_echo: ResidualEchoSuppressor,
    ns: NoiseSuppressor,
    agc: AutomaticGainControl,
    config: DspConfig,
}

impl DspPipeline {
    pub fn new(config: DspConfig) -> Self {
        let num_partitions = (config.aec_echo_tail_ms as usize / 20).max(1);
        Self {
            hpf: BiquadHpf::new(),
            clipper: SoftClipper::new(config.soft_clip_drive),
            aec: AcousticEchoCanceller::new(num_partitions),
            residual_echo: ResidualEchoSuppressor::new(),
            ns: NoiseSuppressor::new(config.noise_suppression_strength),
            agc: AutomaticGainControl::new(config.agc_target_level),
            config,
        }
    }

    /// Process a 960-sample frame of captured microphone audio in-place.
    pub fn process(&mut self, frame: &mut [f32]) {
        let _ = self.preprocess_capture(frame);
        self.postprocess_capture(frame);
    }

    /// Apply the full pre-detection processing chain in-place.
    ///
    /// Order: HPF → soft clip → AEC → NS (spectral Wiener).
    /// The spectral NS handles per-bin frequency analysis internally,
    /// so pre/de-emphasis is bypassed when NS is active.
    pub fn preprocess_capture(&mut self, frame: &mut [f32]) -> CaptureAnalysis {
        debug_assert_eq!(frame.len(), FRAME_SIZE);

        self.run_enhancement(frame);

        let analysis = CaptureAnalysis {
            current_render: self.residual_echo.render_analysis(frame),
        };
        if self.config.aec_enabled {
            let coherence = analysis.current_render.coherence;
            self.aec.cancel(frame, coherence);
            self.residual_echo.suppress(frame);
        }

        self.run_ns(frame);
        analysis
    }

    /// Apply post-detection gain shaping (AGC) to the capture frame.
    pub fn postprocess_capture(&mut self, frame: &mut [f32]) {
        debug_assert_eq!(frame.len(), FRAME_SIZE);
        if self.config.agc_enabled {
            self.agc.adjust(frame);
        }
    }

    /// Feed a frame of speaker/playback audio as the AEC reference signal.
    /// Call this every time a frame is sent to the speakers.
    pub fn feed_reference(&mut self, reference: &[f32]) {
        if self.config.aec_enabled {
            self.aec.feed_reference(reference);
            self.residual_echo.update_reference(reference);
        }
    }

    /// Reset the AEC filter. Call on divergence to stop persistent screeching.
    pub fn reset_aec(&mut self) {
        if self.config.aec_enabled {
            self.aec.reset();
        }
    }

    pub fn config(&self) -> &DspConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: DspConfig) {
        self.ns.strength = config.noise_suppression_strength;
        self.agc.target_level = config.agc_target_level;
        self.clipper.drive = config.soft_clip_drive.max(1.0);
        self.config = config;
    }

    /// Fill DSP-related fields of a unit metrics snapshot.
    pub(crate) fn fill_metrics(&self, out: &mut UnitMetricsSnapshot) {
        out.noise_suppressor = self.ns.metrics();
        out.agc = self.agc.metrics();
        out.residual_echo = self.residual_echo.metrics();
    }

    fn run_enhancement(&mut self, frame: &mut [f32]) {
        if self.config.hpf_enabled {
            self.hpf.process(frame);
        }
        if self.config.soft_clip_drive > 1.0 {
            self.clipper.process(frame);
        }
    }

    fn run_ns(&mut self, frame: &mut [f32]) {
        if self.config.noise_suppression_enabled {
            self.ns.suppress(frame);
        }
    }
}

// ─── Playback (receive-side) processor ──────────────────────────────────────

/// Noise suppression strength used on the receive/playback path.
/// Lower than capture-side since received audio is already encoded clean;
/// this targets codec quantization noise, DTX comfort noise, and any
/// residual hiss the sender's capture NS didn't fully remove.
const PLAYBACK_NS_STRENGTH: f32 = 0.65;

/// Lightweight DSP for the receive path: HPF + spectral NS.
///
/// Runs on the mixed playback audio just before it enters the output ring
/// buffer. No AEC/AGC needed — those are capture-only concerns.
///
/// Pipeline: HPF (80 Hz) → spectral Wiener NS
pub struct PlaybackProcessor {
    hpf: BiquadHpf,
    ns: NoiseSuppressor,
}

impl Default for PlaybackProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackProcessor {
    pub fn new() -> Self {
        Self {
            hpf: BiquadHpf::new(),
            ns: NoiseSuppressor::new(PLAYBACK_NS_STRENGTH),
        }
    }

    /// Process a 960-sample mixed playback frame in-place.
    pub fn process(&mut self, frame: &mut [f32]) {
        debug_assert_eq!(frame.len(), FRAME_SIZE);
        self.hpf.process(frame);
        self.ns.suppress(frame);
    }
}

/// Shared reference-signal buffer for feeding playback audio to AEC from
/// the playback thread.
pub type SharedRefBuffer = Arc<Mutex<ReferenceRingBuffer>>;

pub fn new_shared_ref_buffer() -> SharedRefBuffer {
    Arc::new(Mutex::new(ReferenceRingBuffer::new()))
}
