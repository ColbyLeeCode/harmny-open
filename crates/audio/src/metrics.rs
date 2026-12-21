//! Unit-level metrics for voice pipeline components.
//!
//! Used by the voice wizard debug log to expose internal state for
//! root-cause analysis of transient audio issues (gain drift, cutouts).

use std::fmt;

/// Metrics snapshot for the noise suppressor.
#[derive(Clone, Debug, Default)]
pub struct NoiseSuppressorMetrics {
    pub noise_floor: f32,
    pub signal_level: f32,
    pub snr: f32,
    pub effective_gain: f32,
    pub strength: f32,
    /// Number of frequency bins with gain > 0.5 (speech-active bins).
    pub active_bins: u32,
}

/// Metrics snapshot for the AGC.
#[derive(Clone, Debug, Default)]
pub struct AgcMetrics {
    pub current_gain: f32,
    pub target_level: f32,
    pub input_rms: f32,
}

/// Metrics snapshot for the residual echo suppressor.
#[derive(Clone, Debug, Default)]
pub struct ResidualEchoMetrics {
    pub current_gain: f32,
    pub ref_rms: f32,
    pub capture_rms: f32,
    pub coherence: f32,
    pub ref_silent_frames: u32,
}

/// Metrics snapshot for the VAD (AdaptiveSpeechDetector).
#[derive(Clone, Debug, Default)]
pub struct VadMetrics {
    pub speaking: bool,
    pub level: f32,
    pub noise_floor: f32,
    pub smoothed_rms: f32,
    pub open_threshold: f32,
    pub close_threshold: f32,
}

/// Metrics snapshot for the speaker-safe controller.
#[derive(Clone, Debug, Default)]
pub struct SpeakerSafeMetrics {
    pub blocked: bool,
    pub transmit_ready: bool,
    pub block_hold: u32,
    pub duck: bool,
}

/// Metrics snapshot for the feedback detector.
#[derive(Clone, Debug, Default)]
pub struct FeedbackMetrics {
    pub blocking: bool,
    pub hold_remaining: u32,
}

/// Metrics snapshot for the pipeline gating.
#[derive(Clone, Debug, Default)]
pub struct PipelineMetrics {
    pub gate_open: bool,
    pub ready_frames: usize,
    pub preroll_frames: usize,
}

/// Metrics snapshot for the playback ring buffer.
#[derive(Clone, Debug, Default)]
pub struct PlaybackBufferMetrics {
    pub occupancy_frames: usize,
}

/// A timestamped snapshot for time-series debugging.
#[derive(Clone, Debug)]
pub struct UnitMetricsEntry {
    /// Elapsed seconds since session start.
    pub elapsed_secs: f64,
    /// Frames captured in this sampling window (indicates if capture was active).
    pub frames_in_window: u32,
    pub snapshot: UnitMetricsSnapshot,
}

/// Full snapshot of all voice pipeline unit metrics.
#[derive(Clone, Debug, Default)]
pub struct UnitMetricsSnapshot {
    pub noise_suppressor: NoiseSuppressorMetrics,
    pub agc: AgcMetrics,
    pub residual_echo: ResidualEchoMetrics,
    pub vad: VadMetrics,
    pub speaker_safe: SpeakerSafeMetrics,
    pub feedback: FeedbackMetrics,
    pub pipeline: PipelineMetrics,
    pub playback_buffer: PlaybackBufferMetrics,
}

impl fmt::Display for NoiseSuppressorMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "NS: nf={:.4} sl={:.4} snr={:.1} gain={:.3} str={:.2}",
            self.noise_floor, self.signal_level, self.snr, self.effective_gain, self.strength
        )
    }
}

impl fmt::Display for AgcMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AGC: gain={:.3} target={:.3} rms={:.4}",
            self.current_gain, self.target_level, self.input_rms
        )
    }
}

impl fmt::Display for ResidualEchoMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Echo: gain={:.2} ref_rms={:.3} cap={:.3} coh={:.2} ref_silent={}",
            self.current_gain,
            self.ref_rms,
            self.capture_rms,
            self.coherence,
            self.ref_silent_frames
        )
    }
}

impl fmt::Display for VadMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VAD: spk={} lvl={:.3} nf={:.4} smr={:.4} open={:.4} close={:.4}",
            if self.speaking { 1 } else { 0 },
            self.level,
            self.noise_floor,
            self.smoothed_rms,
            self.open_threshold,
            self.close_threshold
        )
    }
}

impl fmt::Display for SpeakerSafeMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SS: blocked={} tx={} hold={} duck={}",
            if self.blocked { 1 } else { 0 },
            if self.transmit_ready { 1 } else { 0 },
            self.block_hold,
            if self.duck { 1 } else { 0 }
        )
    }
}

impl fmt::Display for FeedbackMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "FB: block={} hold={}",
            if self.blocking { 1 } else { 0 },
            self.hold_remaining
        )
    }
}

impl fmt::Display for PipelineMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Pipe: gate={} ready={} preroll={}",
            if self.gate_open { 1 } else { 0 },
            self.ready_frames,
            self.preroll_frames
        )
    }
}

impl fmt::Display for PlaybackBufferMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PBuf: occ={}", self.occupancy_frames)
    }
}

impl UnitMetricsEntry {
    /// Full block: timestamp, capture activity, and all unit metrics.
    pub fn format_entry(&self) -> String {
        let cap = if self.frames_in_window > 0 {
            format!("capturing={}", self.frames_in_window)
        } else {
            String::from("idle")
        };
        let mut out = format!("t={:.2}s {} ", self.elapsed_secs, cap);
        out.push('\n');
        out.push_str(&format!("  {}\n", self.snapshot.noise_suppressor));
        out.push_str(&format!("  {}\n", self.snapshot.agc));
        out.push_str(&format!("  {}\n", self.snapshot.vad));
        out.push_str(&format!("  {}\n", self.snapshot.speaker_safe));
        out.push_str(&format!("  {}\n", self.snapshot.feedback));
        out.push_str(&format!("  {}\n", self.snapshot.residual_echo));
        out.push_str(&format!("  {}\n", self.snapshot.pipeline));
        out.push_str(&format!("  {}\n", self.snapshot.playback_buffer));
        out
    }
}

impl UnitMetricsSnapshot {
    /// Compact one-line-per-unit format for copy-paste into debug reports.
    pub fn format_units_section(&self) -> String {
        let mut out = String::from("--- Units ---\n");
        out.push_str(&format!("{}\n", self.noise_suppressor));
        out.push_str(&format!("{}\n", self.agc));
        out.push_str(&format!("{}\n", self.vad));
        out.push_str(&format!("{}\n", self.speaker_safe));
        out.push_str(&format!("{}\n", self.feedback));
        out.push_str(&format!("{}\n", self.residual_echo));
        out.push_str(&format!("{}\n", self.pipeline));
        out.push_str(&format!("{}\n", self.playback_buffer));
        out
    }
}
