use std::collections::VecDeque;

use crate::codec::FRAME_SIZE;
use crate::dsp::{DspConfig, DspPipeline, RenderAnalysis};
use crate::metrics::UnitMetricsSnapshot;
use crate::utils::{block_coherence, block_rms};

const FRAME_DURATION_MS: u32 = 20;
const DEFAULT_ECHO_TAIL_MS: u32 = 320;
const DEFAULT_AGC_TARGET_LEVEL: f32 = 0.10;
const DEFAULT_PREROLL_MS: u32 = 120;
const DEFAULT_ATTACK_MS: u32 = 40;
const DEFAULT_HOLD_MS: u32 = 360;
const DEFAULT_SPEAKER_SAFE_BLOCK_HOLD_MS: u32 = 320;
const DEFAULT_SPEAKER_SAFE_DUCK_HOLD_MS: u32 = 240;
const MAX_RENDER_HISTORY_FRAMES: usize = 48;
const RENDER_ACTIVE_RMS: f32 = 0.003;
const DELAYED_RENDER_ACTIVE_RMS: f32 = 0.004;
const HARD_ECHO_BLOCK_COHERENCE: f32 = 0.90;
const HARD_ECHO_BLOCK_RATIO: f32 = 1.55;
const CURRENT_RENDER_BLOCK_COHERENCE: f32 = 0.90;
const CURRENT_RENDER_BLOCK_RATIO: f32 = 1.55;
const DELAYED_RENDER_BLOCK_COHERENCE: f32 = 0.74;
const DELAYED_RENDER_BLOCK_RATIO: f32 = 1.90;
const NEAR_END_OVERRIDE_LEVEL: f32 = 0.72;
const NEAR_END_OVERRIDE_RMS: f32 = 0.028;
const NEAR_END_OVERRIDE_RATIO: f32 = 1.45;
const NEAR_END_OVERRIDE_MAX_COHERENCE: f32 = 0.82;

/// Max frames queued for transmit. Caps burst size to avoid packet buildup
/// and potential buzzing from sudden large sends (300 ms at 20 ms/frame).
const MAX_READY_FRAMES: usize = 15;

/// Min VAD level for transmission when gate enabled. Aligns transmit with UI indicator
/// (green shows when level > 0.01). Slightly below 0.02 so 100% sensitivity feels responsive.
const MIN_TRANSMIT_LEVEL: f32 = 0.015;

// 0–70% maps to effective 0–1.0. 70–100% maps to 1.0–2.5 for quiet mics / soft speech.
const SENSITIVITY_UI_AT_UNITY: f32 = 0.70;
const EFFECTIVE_SENSITIVITY_CAP: f32 = 2.5;

// Feedback loop detection: capture grows while coherent with reference.
const FEEDBACK_COHERENCE_MIN: f32 = 0.86;
const FEEDBACK_REF_RMS_MIN: f32 = 0.004;
const FEEDBACK_GROWTH_RATIO: f32 = 1.10;
const FEEDBACK_GROWTH_STREAK: u32 = 3;
const FEEDBACK_HOLD_MS: u32 = 400;

#[derive(Debug, Clone)]
pub struct VoicePipelineConfig {
    pub vad_sensitivity: f32,
    pub echo_cancellation: bool,
    pub speaker_safe_mode: bool,
    pub noise_suppression_amount: f32,
    pub agc_enabled: bool,
    pub agc_target_level: f32,
}

impl Default for VoicePipelineConfig {
    fn default() -> Self {
        Self {
            vad_sensitivity: 0.30,
            echo_cancellation: true,
            speaker_safe_mode: false,
            noise_suppression_amount: 0.65,
            agc_enabled: true,
            agc_target_level: DEFAULT_AGC_TARGET_LEVEL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeechState {
    pub speaking: bool,
    pub level: f32,
    pub playback_duck: bool,
    pub transmit_ready: bool,
}

pub struct VoicePipeline {
    config: VoicePipelineConfig,
    dsp: DspPipeline,
    detector: AdaptiveSpeechDetector,
    speaker_safe: SpeakerSafeController,
    feedback: FeedbackDetector,
    render_history: VecDeque<[f32; FRAME_SIZE]>,
    preroll: VecDeque<[f32; FRAME_SIZE]>,
    ready_frames: VecDeque<[f32; FRAME_SIZE]>,
    preroll_frames: usize,
    gate_open: bool,
}

impl VoicePipeline {
    pub fn new(config: VoicePipelineConfig) -> Self {
        let preroll_frames = ms_to_frames(DEFAULT_PREROLL_MS);
        Self {
            dsp: DspPipeline::new(dsp_config_from_voice(&config)),
            detector: AdaptiveSpeechDetector::new(ui_to_effective_sensitivity(
                config.vad_sensitivity,
            )),
            speaker_safe: SpeakerSafeController::new(),
            feedback: FeedbackDetector::new(),
            config,
            render_history: VecDeque::with_capacity(MAX_RENDER_HISTORY_FRAMES),
            preroll: VecDeque::with_capacity(preroll_frames),
            ready_frames: VecDeque::with_capacity(preroll_frames * 2),
            preroll_frames,
            gate_open: false,
        }
    }

    pub fn feed_playback_reference(&mut self, reference: &[f32]) {
        self.dsp.feed_reference(reference);
        let mut frame = [0.0; FRAME_SIZE];
        frame.copy_from_slice(reference);
        self.render_history.push_back(frame);
        while self.render_history.len() > MAX_RENDER_HISTORY_FRAMES {
            self.render_history.pop_front();
        }
    }

    pub fn update_vad_sensitivity(&mut self, sensitivity: f32) {
        self.config.vad_sensitivity = sensitivity.clamp(0.0, 1.0);
        self.detector
            .set_sensitivity(ui_to_effective_sensitivity(self.config.vad_sensitivity));
    }

    pub fn update_echo_cancellation(&mut self, enabled: bool) {
        self.config.echo_cancellation = enabled;
        self.refresh_dsp_config();
    }

    pub fn update_speaker_safe_mode(&mut self, enabled: bool) {
        self.config.speaker_safe_mode = enabled;
        if !enabled {
            self.speaker_safe.reset();
            self.feedback.reset();
        }
    }

    pub fn update_noise_suppression_amount(&mut self, amount: f32) {
        self.config.noise_suppression_amount = amount.clamp(0.0, 1.0);
        self.refresh_dsp_config();
    }

    pub fn process_capture_frame(&mut self, frame: &[f32], gate_enabled: bool) -> SpeechState {
        debug_assert_eq!(frame.len(), FRAME_SIZE);

        let mut processed = [0.0; FRAME_SIZE];
        processed.copy_from_slice(frame);
        let analysis = self.dsp.preprocess_capture(&mut processed);
        let detected = self.detector.update(&processed);
        let processed_rms = block_rms(&processed);
        let current_render = RenderMatch::from(analysis.current_render);
        let delayed_render = RenderMatch::from_history(frame, &self.render_history);

        let feedback_block = self.feedback.update(
            processed_rms,
            current_render.reference_rms,
            current_render.coherence.max(delayed_render.coherence),
        );
        if feedback_block {
            self.dsp.reset_aec();
        }

        let decision = self.speaker_safe.evaluate(
            self.config.speaker_safe_mode,
            gate_enabled,
            detected,
            processed_rms,
            current_render,
            delayed_render,
        );

        if decision.blocked || feedback_block {
            self.detector.force_silence();
            self.drop_transmit_audio();
            return self.silent_state(decision.playback_duck);
        }

        self.dsp.postprocess_capture(&mut processed);
        self.route_frame(processed, decision.transmit_ready);

        SpeechState {
            speaking: decision.speaking,
            level: decision.level,
            playback_duck: decision.playback_duck,
            transmit_ready: decision.transmit_ready,
        }
    }

    pub fn pop_transmit_frame(&mut self, out: &mut [f32]) -> bool {
        debug_assert_eq!(out.len(), FRAME_SIZE);
        if let Some(frame) = self.ready_frames.pop_front() {
            out.copy_from_slice(&frame);
            true
        } else {
            false
        }
    }

    pub fn clear_pending_audio(&mut self) {
        self.drop_transmit_audio();
        self.speaker_safe.reset();
        self.feedback.reset();
        self.dsp.reset_aec();
    }

    /// Reset the AEC filter. Call when recovering from divergence or when
    /// clearing state (e.g. on mute) to avoid persistent screeching.
    pub fn reset_aec(&mut self) {
        self.dsp.reset_aec();
    }

    fn refresh_dsp_config(&mut self) {
        self.dsp.set_config(dsp_config_from_voice(&self.config));
    }

    fn silent_state(&mut self, playback_duck: bool) -> SpeechState {
        SpeechState {
            speaking: false,
            level: 0.0,
            playback_duck,
            transmit_ready: false,
        }
    }

    fn drop_transmit_audio(&mut self) {
        self.preroll.clear();
        self.ready_frames.clear();
        self.gate_open = false;
    }

    fn route_frame(&mut self, frame: [f32; FRAME_SIZE], transmit_ready: bool) {
        if transmit_ready {
            if !self.gate_open {
                self.flush_preroll();
                self.gate_open = true;
            }
            self.push_ready_frame(frame);
            return;
        }

        self.gate_open = false;
        self.preroll.push_back(frame);
        while self.preroll.len() > self.preroll_frames {
            self.preroll.pop_front();
        }
    }

    fn push_ready_frame(&mut self, frame: [f32; FRAME_SIZE]) {
        while self.ready_frames.len() >= MAX_READY_FRAMES {
            self.ready_frames.pop_front();
        }
        self.ready_frames.push_back(frame);
    }

    fn flush_preroll(&mut self) {
        let n = self.preroll.len();
        if n == 0 {
            return;
        }
        // Collect into a local buffer first to satisfy the borrow checker:
        // drain() holds &mut self.preroll for the loop duration, which would
        // conflict with the &mut self required by push_ready_frame.
        // Linear fade-in ramp: frame 0 near-silence → last frame full amplitude,
        // preventing the sudden noise burst when pre-speech audio is flushed at gate open.
        let frames: Vec<[f32; FRAME_SIZE]> = self
            .preroll
            .drain(..)
            .enumerate()
            .map(|(i, mut frame)| {
                let gain = (i + 1) as f32 / n as f32;
                for s in frame.iter_mut() {
                    *s *= gain;
                }
                frame
            })
            .collect();
        for frame in frames {
            self.push_ready_frame(frame);
        }
    }

    /// Fill a unit metrics snapshot from all pipeline components.
    /// `playback_occupancy_frames` is the number of frames in the playback ring buffer (0 if unavailable).
    pub fn fill_metrics(&self, out: &mut UnitMetricsSnapshot, playback_occupancy_frames: usize) {
        self.dsp.fill_metrics(out);
        out.vad = self.detector.metrics();
        out.speaker_safe = self.speaker_safe.metrics();
        out.feedback = self.feedback.metrics();
        out.pipeline = crate::metrics::PipelineMetrics {
            gate_open: self.gate_open,
            ready_frames: self.ready_frames.len(),
            preroll_frames: self.preroll.len(),
        };
        out.playback_buffer = crate::metrics::PlaybackBufferMetrics {
            occupancy_frames: playback_occupancy_frames,
        };
    }
}

fn dsp_config_from_voice(config: &VoicePipelineConfig) -> DspConfig {
    DspConfig {
        aec_enabled: config.echo_cancellation,
        aec_echo_tail_ms: DEFAULT_ECHO_TAIL_MS,
        noise_suppression_enabled: config.noise_suppression_amount > 0.0,
        agc_enabled: config.agc_enabled,
        agc_target_level: config.agc_target_level,
        noise_suppression_strength: config.noise_suppression_amount,
        hpf_enabled: true,
        soft_clip_drive: 1.5,
        pre_emphasis_alpha: 0.97,
    }
}

fn ms_to_frames(ms: u32) -> usize {
    ms.div_ceil(FRAME_DURATION_MS) as usize
}

/// Maps UI sensitivity 0..1 to effective detector sensitivity.
/// 0–70%: linear 0→1.0. 70–100%: linear 1.0→2.5 (for quiet mics / soft speech).
fn ui_to_effective_sensitivity(ui: f32) -> f32 {
    let u = ui.clamp(0.0, 1.0);
    if u <= SENSITIVITY_UI_AT_UNITY {
        u / SENSITIVITY_UI_AT_UNITY
    } else {
        let t = (u - SENSITIVITY_UI_AT_UNITY) / (1.0 - SENSITIVITY_UI_AT_UNITY);
        1.0 + t * (EFFECTIVE_SENSITIVITY_CAP - 1.0)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct RenderMatch {
    coherence: f32,
    reference_rms: f32,
    capture_rms: f32,
}

impl RenderMatch {
    fn from_history(capture: &[f32], history: &VecDeque<[f32; FRAME_SIZE]>) -> Self {
        let capture_rms = block_rms(capture);
        let mut best = Self {
            capture_rms,
            ..Self::default()
        };

        for reference in history.iter().rev() {
            let reference_rms = block_rms(reference);
            if reference_rms < 0.003 {
                continue;
            }

            let coherence = block_coherence(capture, reference);
            if coherence > best.coherence {
                best.coherence = coherence;
                best.reference_rms = reference_rms;
            }
        }

        best
    }

    fn is_render_active(self, min_reference_rms: f32) -> bool {
        self.reference_rms >= min_reference_rms
    }

    fn is_far_end_dominant(
        self,
        min_reference_rms: f32,
        coherence: f32,
        capture_ratio: f32,
    ) -> bool {
        self.reference_rms >= min_reference_rms
            && self.capture_rms >= 0.003
            && self.coherence >= coherence
            && self.capture_rms <= self.reference_rms * capture_ratio
    }
}

impl From<RenderAnalysis> for RenderMatch {
    fn from(value: RenderAnalysis) -> Self {
        Self {
            coherence: value.coherence,
            reference_rms: value.reference_rms,
            capture_rms: value.capture_rms,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DetectorResult {
    speaking: bool,
    level: f32,
}

struct AdaptiveSpeechDetector {
    sensitivity: f32,
    noise_floor: f32,
    smoothed_rms: f32,
    ui_level: f32,
    attack_frames: u32,
    hold_frames: u32,
    above_open_frames: u32,
    hold_counter: u32,
    speaking: bool,
}

impl AdaptiveSpeechDetector {
    fn new(sensitivity: f32) -> Self {
        Self {
            sensitivity: sensitivity.clamp(0.0, EFFECTIVE_SENSITIVITY_CAP),
            noise_floor: 0.0015,
            smoothed_rms: 0.0,
            ui_level: 0.0,
            attack_frames: ms_to_frames(DEFAULT_ATTACK_MS) as u32,
            hold_frames: ms_to_frames(DEFAULT_HOLD_MS) as u32,
            above_open_frames: 0,
            hold_counter: 0,
            speaking: false,
        }
    }

    fn set_sensitivity(&mut self, sensitivity: f32) {
        self.sensitivity = sensitivity.clamp(0.0, EFFECTIVE_SENSITIVITY_CAP);
    }

    fn force_silence(&mut self) {
        self.above_open_frames = 0;
        self.hold_counter = 0;
        self.speaking = false;
        self.ui_level = 0.0;
    }

    fn update(&mut self, frame: &[f32]) -> DetectorResult {
        let rms = block_rms(frame);
        self.update_noise_floor(rms);

        self.smoothed_rms = 0.7 * self.smoothed_rms + 0.3 * rms;
        let baseline = self.noise_floor.max(1e-5);
        let open_threshold = self.open_threshold(baseline);
        let close_threshold = self.close_threshold(baseline);

        if self.smoothed_rms >= open_threshold {
            self.above_open_frames = self.above_open_frames.saturating_add(1);
        } else {
            self.above_open_frames = 0;
        }

        if !self.speaking && self.above_open_frames >= self.attack_frames {
            self.speaking = true;
            self.hold_counter = self.hold_frames;
        }

        if self.speaking {
            if self.smoothed_rms >= close_threshold {
                self.hold_counter = self.hold_frames;
            } else if self.hold_counter > 0 {
                self.hold_counter -= 1;
            } else {
                self.speaking = false;
            }
        }

        let level = self.update_level(baseline, open_threshold);
        DetectorResult {
            speaking: self.speaking,
            level,
        }
    }

    fn update_noise_floor(&mut self, rms: f32) {
        if !self.speaking && rms <= self.noise_floor * 2.0 {
            self.noise_floor = 0.93 * self.noise_floor + 0.07 * rms;
        } else {
            let capped = rms.min(self.noise_floor * 1.2);
            self.noise_floor = 0.995 * self.noise_floor + 0.005 * capped;
        }
        self.noise_floor = self.noise_floor.clamp(1e-5, 0.05);
    }

    fn open_threshold(&self, baseline: f32) -> f32 {
        let s = self.sensitivity;
        // s=0: strict (0.05). s=1: 0.008 floor. s>1.2: floor down to 0.002 for quiet mics.
        let ratio = (4.0 - 2.5 * s).max(0.35);
        let absolute_floor = (0.050 - 0.042 * s).max(0.002);
        (baseline * ratio).max(absolute_floor)
    }

    fn close_threshold(&self, baseline: f32) -> f32 {
        let s = self.sensitivity;
        let ratio = (2.5 - 1.2 * s).max(0.4);
        let absolute_floor = (0.010 - 0.006 * s).max(0.001);
        (baseline * ratio).max(absolute_floor)
    }

    fn update_level(&mut self, baseline: f32, open_threshold: f32) -> f32 {
        if !self.speaking {
            self.ui_level *= 0.4;
            if self.ui_level < 0.01 {
                self.ui_level = 0.0;
            }
            return self.ui_level;
        }

        let span = (open_threshold * 3.0).max(1e-5);
        let normalized = ((self.smoothed_rms - baseline) / span).clamp(0.0, 1.0);
        self.ui_level = 0.65 * self.ui_level + 0.35 * normalized;
        self.ui_level
    }

    fn metrics(&self) -> crate::metrics::VadMetrics {
        let baseline = self.noise_floor.max(1e-5);
        crate::metrics::VadMetrics {
            speaking: self.speaking,
            level: self.ui_level,
            noise_floor: self.noise_floor,
            smoothed_rms: self.smoothed_rms,
            open_threshold: self.open_threshold(baseline),
            close_threshold: self.close_threshold(baseline),
        }
    }
}

/// Detects feedback loops: capture RMS growing frame-over-frame while highly
/// coherent with reference. O(1) state, O(1) per-frame. Feedback builds gain
/// each round-trip; speech onset has low coherence with playback.
struct FeedbackDetector {
    prev_capture_rms: f32,
    growth_streak: u32,
    hold_counter: u32,
}

impl FeedbackDetector {
    fn new() -> Self {
        Self {
            prev_capture_rms: 0.0,
            growth_streak: 0,
            hold_counter: 0,
        }
    }

    /// Returns true if feedback detected or hold active (block transmit).
    fn update(&mut self, capture_rms: f32, reference_rms: f32, coherence: f32) -> bool {
        if self.hold_counter > 0 {
            self.hold_counter -= 1;
            return true;
        }

        let conditions = coherence >= FEEDBACK_COHERENCE_MIN
            && reference_rms >= FEEDBACK_REF_RMS_MIN
            && self.prev_capture_rms >= 1e-6
            && capture_rms >= self.prev_capture_rms * FEEDBACK_GROWTH_RATIO;

        if conditions {
            self.growth_streak = self.growth_streak.saturating_add(1);
            if self.growth_streak >= FEEDBACK_GROWTH_STREAK {
                self.hold_counter = ms_to_frames(FEEDBACK_HOLD_MS) as u32;
                self.growth_streak = 0;
                self.prev_capture_rms = capture_rms;
                return true;
            }
        } else {
            self.growth_streak = 0;
        }

        self.prev_capture_rms = capture_rms;
        false
    }

    fn reset(&mut self) {
        self.prev_capture_rms = 0.0;
        self.growth_streak = 0;
        self.hold_counter = 0;
    }

    fn metrics(&self) -> crate::metrics::FeedbackMetrics {
        crate::metrics::FeedbackMetrics {
            blocking: self.hold_counter > 0,
            hold_remaining: self.hold_counter,
        }
    }
}

struct SpeakerSafeController {
    block_hold_frames: u32,
    block_hold_counter: u32,
    duck_hold_frames: u32,
    duck_hold_counter: u32,
    last_blocked: bool,
    last_transmit_ready: bool,
    last_duck: bool,
}

#[derive(Debug, Clone, Copy)]
struct SpeakerDecision {
    speaking: bool,
    level: f32,
    playback_duck: bool,
    transmit_ready: bool,
    blocked: bool,
}

impl SpeakerSafeController {
    fn new() -> Self {
        Self {
            block_hold_frames: ms_to_frames(DEFAULT_SPEAKER_SAFE_BLOCK_HOLD_MS) as u32,
            block_hold_counter: 0,
            duck_hold_frames: ms_to_frames(DEFAULT_SPEAKER_SAFE_DUCK_HOLD_MS) as u32,
            duck_hold_counter: 0,
            last_blocked: false,
            last_transmit_ready: false,
            last_duck: false,
        }
    }

    fn evaluate(
        &mut self,
        enabled: bool,
        gate_enabled: bool,
        detected: DetectorResult,
        capture_rms: f32,
        current_render: RenderMatch,
        delayed_render: RenderMatch,
    ) -> SpeakerDecision {
        let hard_echo_block = current_render.is_far_end_dominant(
            RENDER_ACTIVE_RMS,
            HARD_ECHO_BLOCK_COHERENCE,
            HARD_ECHO_BLOCK_RATIO,
        ) || delayed_render.is_far_end_dominant(
            RENDER_ACTIVE_RMS,
            HARD_ECHO_BLOCK_COHERENCE,
            HARD_ECHO_BLOCK_RATIO,
        );

        if !enabled {
            self.reset();
            let blocked = hard_echo_block;
            let transmit_ready = !blocked
                && if gate_enabled {
                    detected.speaking && detected.level >= MIN_TRANSMIT_LEVEL
                } else {
                    true
                };
            self.last_blocked = blocked;
            self.last_transmit_ready = transmit_ready;
            self.last_duck = false;
            let speaking = detected.speaking && !blocked;
            return SpeakerDecision {
                speaking,
                level: if speaking { detected.level } else { 0.0 },
                playback_duck: false,
                transmit_ready,
                blocked,
            };
        }

        let strongest_render_rms = current_render
            .reference_rms
            .max(delayed_render.reference_rms);
        let far_end_dominant = current_render.is_far_end_dominant(
            RENDER_ACTIVE_RMS,
            CURRENT_RENDER_BLOCK_COHERENCE,
            CURRENT_RENDER_BLOCK_RATIO,
        ) || delayed_render.is_far_end_dominant(
            DELAYED_RENDER_ACTIVE_RMS,
            DELAYED_RENDER_BLOCK_COHERENCE,
            DELAYED_RENDER_BLOCK_RATIO,
        );
        let render_active = current_render.is_render_active(RENDER_ACTIVE_RMS)
            || delayed_render.is_render_active(DELAYED_RENDER_ACTIVE_RMS);
        let near_end_override = render_active
            && detected.speaking
            && detected.level >= NEAR_END_OVERRIDE_LEVEL
            && capture_rms >= NEAR_END_OVERRIDE_RMS
            && capture_rms >= strongest_render_rms * NEAR_END_OVERRIDE_RATIO
            && current_render.coherence <= NEAR_END_OVERRIDE_MAX_COHERENCE
            && delayed_render.coherence <= NEAR_END_OVERRIDE_MAX_COHERENCE;

        if far_end_dominant && !near_end_override {
            self.block_hold_counter = self.block_hold_frames;
        } else if self.block_hold_counter > 0 && !near_end_override {
            self.block_hold_counter -= 1;
        } else {
            self.block_hold_counter = 0;
        }

        let blocked = hard_echo_block || (self.block_hold_counter > 0 && !near_end_override);
        let speaking = detected.speaking && !blocked;
        let transmit_ready = if blocked {
            false
        } else if gate_enabled {
            detected.speaking && detected.level >= MIN_TRANSMIT_LEVEL
        } else {
            true
        };
        let playback_duck = self.update_duck(speaking);

        self.last_blocked = blocked;
        self.last_transmit_ready = transmit_ready;
        self.last_duck = playback_duck;

        SpeakerDecision {
            speaking,
            level: if speaking { detected.level } else { 0.0 },
            playback_duck,
            transmit_ready,
            blocked,
        }
    }

    fn metrics(&self) -> crate::metrics::SpeakerSafeMetrics {
        crate::metrics::SpeakerSafeMetrics {
            blocked: self.last_blocked,
            transmit_ready: self.last_transmit_ready,
            block_hold: self.block_hold_counter,
            duck: self.last_duck,
        }
    }

    fn update_duck(&mut self, speaking: bool) -> bool {
        if speaking {
            self.duck_hold_counter = self.duck_hold_frames;
            return true;
        }

        if self.duck_hold_counter > 0 {
            self.duck_hold_counter -= 1;
            return true;
        }

        false
    }

    fn reset(&mut self) {
        self.block_hold_counter = 0;
        self.duck_hold_counter = 0;
    }
}
