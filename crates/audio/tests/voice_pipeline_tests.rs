//! Voice pipeline integration tests.
//!
//! Exercises the public API of `VoicePipeline` (VAD, echo cancellation,
//! speaker-safe mode, feedback detection, preroll, codec integration).

use std::collections::VecDeque;

use rip_audio::codec::{OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::metrics::UnitMetricsSnapshot;
use rip_audio::utils::block_rms;
use rip_audio::voice_pipeline::{VoicePipeline, VoicePipelineConfig};

fn constant_frame(level: f32) -> [f32; FRAME_SIZE] {
    [level; FRAME_SIZE]
}

fn alternating_frame(level: f32) -> [f32; FRAME_SIZE] {
    let mut frame = [0.0; FRAME_SIZE];
    for (idx, sample) in frame.iter_mut().enumerate() {
        *sample = if idx % 2 == 0 { level } else { -level };
    }
    frame
}

fn config_speech_test() -> VoicePipelineConfig {
    VoicePipelineConfig {
        vad_sensitivity: 0.9,
        noise_suppression_amount: 0.0,
        echo_cancellation: false,
        ..VoicePipelineConfig::default()
    }
}

fn wait_until_speaking(
    pipeline: &mut VoicePipeline,
    frame: &[f32; FRAME_SIZE],
    gate_enabled: bool,
    max_frames: usize,
) -> bool {
    for _ in 0..max_frames {
        if pipeline.process_capture_frame(frame, gate_enabled).speaking {
            return true;
        }
    }
    false
}

fn sine_frame(freq_hz: f32, frame_idx: usize) -> [f32; FRAME_SIZE] {
    let sr = 48_000.0f32;
    let offset = frame_idx * FRAME_SIZE;
    let mut frame = [0.0; FRAME_SIZE];
    for (i, s) in frame.iter_mut().enumerate() {
        let t = (offset + i) as f32 / sr;
        *s = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.04;
    }
    frame
}

// ─── Gate / VAD ─────────────────────────────────────────────────────────────

#[test]
fn background_noise_stays_closed() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig::default());
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..80 {
        let state = pipeline.process_capture_frame(&constant_frame(0.002), true);
        assert!(
            !state.speaking,
            "noise opened gate with level {}",
            state.level
        );
    }

    assert!(!pipeline.pop_transmit_frame(&mut out));
}

#[test]
fn sensitivity_zero_rejects_room_noise() {
    let config = VoicePipelineConfig {
        vad_sensitivity: 0.0,
        ..VoicePipelineConfig::default()
    };
    let mut pipeline = VoicePipeline::new(config);
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..100 {
        let state = pipeline.process_capture_frame(&constant_frame(0.012), true);
        assert!(
            !state.speaking,
            "room noise must not open gate at sensitivity 0"
        );
    }
    assert!(!pipeline.pop_transmit_frame(&mut out));
}

#[test]
fn sensitivity_one_accepts_whispers() {
    let config = VoicePipelineConfig {
        vad_sensitivity: 1.0,
        noise_suppression_amount: 0.0,
        echo_cancellation: false,
        ..VoicePipelineConfig::default()
    };
    let mut pipeline = VoicePipeline::new(config);

    let whisper = alternating_frame(0.02);
    assert!(
        wait_until_speaking(&mut pipeline, &whisper, true, 80),
        "sensitivity 1: whisper-level signal should eventually open gate"
    );
}

#[test]
fn gate_disabled_always_transmits() {
    let config = VoicePipelineConfig {
        vad_sensitivity: 0.0,
        noise_suppression_amount: 0.0,
        echo_cancellation: false,
        speaker_safe_mode: false,
        ..VoicePipelineConfig::default()
    };
    let mut pipeline = VoicePipeline::new(config);
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..5 {
        let state = pipeline.process_capture_frame(&constant_frame(0.005), false);
        assert!(
            state.transmit_ready,
            "gate disabled: low level should still transmit"
        );
    }
    assert!(
        pipeline.pop_transmit_frame(&mut out),
        "gate disabled: should have frames"
    );
}

#[test]
fn min_transmit_level_blocks_low() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut buf = [0.0; FRAME_SIZE];

    for _ in 0..10 {
        let state = pipeline.process_capture_frame(&constant_frame(0.001), true);
        assert!(
            !state.transmit_ready,
            "near-silence (0.001) must not satisfy min transmit level"
        );
    }
    assert!(!pipeline.pop_transmit_frame(&mut buf));
}

#[test]
fn max_ready_frames_cap() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..100 {
        pipeline.process_capture_frame(&constant_frame(0.05), true);
    }
    let mut count = 0;
    while pipeline.pop_transmit_frame(&mut out) {
        count += 1;
        assert!(count <= 20, "MAX_READY_FRAMES cap: unbounded buildup");
    }
}

#[test]
fn clear_pending_empties_queues() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    for _ in 0..8 {
        pipeline.process_capture_frame(&constant_frame(0.05), true);
    }
    pipeline.clear_pending_audio();

    let mut out = [0.0; FRAME_SIZE];
    assert!(
        !pipeline.pop_transmit_frame(&mut out),
        "clear_pending should empty ready_frames"
    );
}

#[test]
fn full_dsp_config_no_excessive_artifacts() {
    let config = VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        noise_suppression_amount: 0.55,
        ..VoicePipelineConfig::default()
    };
    let mut pipeline = VoicePipeline::new(config);
    let sr = 48_000.0f32;

    let reference: [f32; FRAME_SIZE] =
        std::array::from_fn(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr).sin() * 0.035);
    let mut transmitted_rms = Vec::new();
    let mut max_disc = 0.0f32;
    let mut out = [0.0; FRAME_SIZE];

    for i in 0..80 {
        pipeline.feed_playback_reference(&reference);
        let near_end_level = if i < 30 { 0.005 } else { 0.04 };
        let capture: [f32; FRAME_SIZE] = std::array::from_fn(|j| {
            reference[j] * 0.6 + ((j as f32 * 0.01 + i as f32 * 0.05).sin() * near_end_level)
        });
        pipeline.process_capture_frame(&capture, false);
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted_rms.push(block_rms(&out));
            let d = out
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0f32, f32::max);
            max_disc = max_disc.max(d);
        }
    }

    let _transmitted_count = transmitted_rms.len();
    if transmitted_rms.len() >= 10 {
        let mean: f32 = transmitted_rms.iter().sum::<f32>() / transmitted_rms.len() as f32;
        let var: f32 = transmitted_rms
            .iter()
            .map(|r| (r - mean).powi(2))
            .sum::<f32>()
            / transmitted_rms.len() as f32;
        const VAR_RATIO_THRESHOLD: f32 = 0.35;
        let var_threshold = mean * mean * VAR_RATIO_THRESHOLD;
        assert!(
            var < var_threshold,
            "Transmitted RMS should not oscillate strongly (heartbeat); var={var:.6} mean={mean:.6}"
        );
    }
    const MAX_DISC_THRESHOLD: f32 = 0.35;
    assert!(
        max_disc < MAX_DISC_THRESHOLD,
        "Transmitted audio should not have excessive cracking; max sample delta={max_disc:.4}"
    );
}

#[test]
fn speech_onset_flushes_preroll() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..4 {
        pipeline.process_capture_frame(&alternating_frame(0.002), true);
    }

    let speech = alternating_frame(0.04);
    assert!(
        wait_until_speaking(&mut pipeline, &speech, true, 40),
        "speech onset should eventually open gate"
    );

    let mut flushed = 0;
    while pipeline.pop_transmit_frame(&mut out) {
        flushed += 1;
    }

    assert!(flushed >= 4, "expected preroll flush, got {flushed} frames");
}

#[test]
fn holdover_keeps_short_pause_open() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut out = [0.0; FRAME_SIZE];

    let speech = alternating_frame(0.05);
    assert!(
        wait_until_speaking(&mut pipeline, &speech, true, 40),
        "precondition failed: speech should open gate before pause test"
    );

    let state = pipeline.process_capture_frame(&alternating_frame(0.008), true);
    assert!(state.speaking, "short pause should remain open");

    let mut emitted = 0;
    while pipeline.pop_transmit_frame(&mut out) {
        emitted += 1;
    }

    assert!(
        emitted >= 3,
        "holdover should continue sending, got {emitted}"
    );
}

// ─── Echo / speaker-safe ──────────────────────────────────────────────────────

#[test]
fn echo_cancellation_reduces_reference_leak() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig::default());
    let reference = constant_frame(0.04);
    let mut out = [0.0; FRAME_SIZE];
    let mut speaking_frames = 0;
    let mut transmitted_frames = 0;

    for _ in 0..80 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&reference, true);
        if state.speaking {
            speaking_frames += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted_frames += 1;
        }
    }

    assert!(
        speaking_frames <= 2,
        "echo-only capture should not keep speaking state open: {speaking_frames}"
    );
    assert!(
        transmitted_frames <= 2,
        "echo-only capture should not keep producing transmit frames: {transmitted_frames}"
    );
}

#[test]
fn delayed_render_history_blocks_laptop_style_echo() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig::default());
    let reference = constant_frame(0.05);
    let silence = constant_frame(0.0);
    let mut out = [0.0; FRAME_SIZE];
    let mut speaking_frames = 0;
    let mut transmitted_frames = 0;

    for _ in 0..6 {
        pipeline.feed_playback_reference(&reference);
        pipeline.process_capture_frame(&silence, true);
    }

    for _ in 0..30 {
        pipeline.feed_playback_reference(&silence);
        let state = pipeline.process_capture_frame(&reference, true);
        if state.speaking {
            speaking_frames += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted_frames += 1;
        }
    }

    assert!(
        speaking_frames <= 2,
        "delayed render echo should not open speech gate repeatedly: {speaking_frames}"
    );
    assert!(
        transmitted_frames <= 2,
        "delayed render echo should not keep transmitting: {transmitted_frames}"
    );
}

#[test]
fn speaker_safe_blocks_far_end_dominant_retransmit() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.04);
    let capture = constant_frame(0.07);
    let mut out = [0.0; FRAME_SIZE];
    let mut speaking_frames = 0;
    let mut transmitted_frames = 0;

    for _ in 0..12 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        if state.speaking {
            speaking_frames += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted_frames += 1;
        }
    }

    assert_eq!(
        speaking_frames, 0,
        "speaker-safe mode should keep far-end-dominant capture closed"
    );
    assert_eq!(
        transmitted_frames, 0,
        "speaker-safe mode should not retransmit far-end-dominant capture"
    );
}

#[test]
fn speaker_safe_ducks_playback_for_near_end_speech() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut spoke = false;
    let mut ducked = false;

    // Prime with quiet reference so the NS noise floor settles low.
    let silence = [0.001f32; FRAME_SIZE];
    for _ in 0..15 {
        pipeline.feed_playback_reference(&silence);
        pipeline.process_capture_frame(&silence, true);
    }

    // Now feed reference + strong near-end speech. Near-end should be
    // detected before the NS minimum-statistics can track it as noise.
    for i in 0..12 {
        let reference = sine_frame(440.0, i);
        let mut capture = [0.0f32; FRAME_SIZE];
        for (j, s) in capture.iter_mut().enumerate() {
            let t = (i * FRAME_SIZE + j) as f32 / 48_000.0;
            let near = (2.0 * std::f32::consts::PI * 300.0 * t).sin() * 0.15;
            *s = reference[j] * 0.3 + near;
        }
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        spoke |= state.speaking;
        ducked |= state.playback_duck;
    }

    assert!(
        spoke,
        "near-end speech should still pass through speaker-safe mode"
    );
    assert!(
        ducked,
        "speaker-safe mode should request playback ducking while near-end speech is active"
    );
}

#[test]
fn double_talk_strong_near_end_overrides_block() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.04);
    let near_end = alternating_frame(0.12);
    let capture: [f32; FRAME_SIZE] = std::array::from_fn(|i| reference[i] + near_end[i]);
    let mut out = [0.0; FRAME_SIZE];
    let mut spoke = false;
    let mut transmitted = false;

    for _ in 0..8 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        spoke |= state.speaking;
        transmitted |= state.transmit_ready;
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted = true;
        }
    }

    assert!(spoke, "strong near-end should open gate during double-talk");
    assert!(
        transmitted,
        "near-end override should allow transmit when local dominates"
    );
}

#[test]
fn double_talk_strong_near_end_allows_transmit() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.04);
    let near_end = alternating_frame(0.12);
    let capture: [f32; FRAME_SIZE] = std::array::from_fn(|i| reference[i] + near_end[i]);
    let mut transmit_ready_count = 0;
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..8 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        if state.transmit_ready {
            transmit_ready_count += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {}
    }

    assert!(
        transmit_ready_count >= 1,
        "strong near-end during double-talk should allow transmit (near_end_override)"
    );
}

#[test]
fn speaker_safe_no_rhythmic_block_unblock() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        noise_suppression_amount: 0.0,
        echo_cancellation: false,
        ..VoicePipelineConfig::default()
    });

    let sr = 48_000.0f32;
    let reference: [f32; FRAME_SIZE] =
        std::array::from_fn(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr).sin() * 0.04);
    let mut blocked_seq = Vec::with_capacity(100);
    let mut out = [0.0; FRAME_SIZE];

    for i in 0..100 {
        pipeline.feed_playback_reference(&reference);
        let capture: [f32; FRAME_SIZE] = std::array::from_fn(|j| {
            reference[j] * 1.5 + ((j as f32 * 0.01 + i as f32 * 0.1).sin() * 0.008)
        });
        let state = pipeline.process_capture_frame(&capture, true);
        blocked_seq.push(!state.transmit_ready);
        while pipeline.pop_transmit_frame(&mut out) {}
    }

    let transitions: usize = blocked_seq.windows(2).filter(|w| w[0] != w[1]).count();
    const MAX_TRANSITIONS: usize = 15;
    assert!(
        transitions < MAX_TRANSITIONS,
        "Speaker-safe should not flip block state every frame (heartbeat); {transitions} transitions in 100 frames"
    );
}

#[test]
fn speaker_safe_holds_block_after_render_drops_briefly() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.04);
    let silence = constant_frame(0.0);
    let leakage = constant_frame(0.045);
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..6 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&leakage, true);
        assert!(
            !state.transmit_ready,
            "far-end-dominant leakage should start blocked"
        );
    }

    for frame_idx in 0..6 {
        pipeline.feed_playback_reference(&silence);
        let state = pipeline.process_capture_frame(&leakage, true);
        assert!(
            !state.transmit_ready,
            "speaker-safe block should hold after render drop on frame {frame_idx}"
        );
        assert!(!pipeline.pop_transmit_frame(&mut out));
    }
}

#[test]
fn double_talk_near_end_override_allows_transmit() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted = 0;

    for i in 0..16 {
        let reference = sine_frame(440.0, i);
        let mut capture = [0.0f32; FRAME_SIZE];
        for (j, s) in capture.iter_mut().enumerate() {
            let t = (i * FRAME_SIZE + j) as f32 / 48_000.0;
            let near = (2.0 * std::f32::consts::PI * 300.0 * t).sin() * 0.14;
            *s = reference[j] * 0.3 + near;
        }
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        if state.transmit_ready {
            transmitted += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted += 1;
        }
    }

    assert!(
        transmitted > 0,
        "Strong near-end during double-talk should override and allow transmit"
    );
}

#[test]
fn double_talk_strong_near_end_passes_through() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    // Use distinct voice-band tones at the original RMS levels. DC playback
    // and a Nyquist-frequency capture do not represent two talkers.
    let reference = sine_frame(450.0, 0).map(|v| v * std::f32::consts::SQRT_2);
    assert!((block_rms(&reference) - 0.04).abs() < 1e-5);
    let near_end = sine_frame(300.0, 0).map(|v| v * (0.09 * std::f32::consts::SQRT_2 / 0.04));
    assert!((block_rms(&near_end) - 0.09).abs() < 1e-5);
    let capture: [f32; FRAME_SIZE] = std::array::from_fn(|i| reference[i] + near_end[i]);
    let mut out = [0.0; FRAME_SIZE];
    let mut spoke = false;
    let mut transmitted = false;

    for _ in 0..12 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, true);
        spoke |= state.speaking;
        transmitted |= state.transmit_ready;
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted = true;
        }
    }

    assert!(
        spoke,
        "Strong near-end should open speech gate during double-talk"
    );
    assert!(
        transmitted,
        "Strong near-end should allow transmit during double-talk (near-end override)"
    );
}

#[test]
fn speaker_safe_does_not_thrash_on_borderline_frames() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.04);
    let borderline = constant_frame(0.052);
    let mut out = [0.0; FRAME_SIZE];

    for frame_idx in 0..16 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&borderline, true);
        assert!(
            !state.transmit_ready,
            "borderline far-end frames should stay blocked without thrash on frame {frame_idx}"
        );
        assert!(!state.speaking);
        assert!(!pipeline.pop_transmit_frame(&mut out));
    }
}

// ─── Feedback / speaker echo (screeching prevention) ─────────────────────────

#[test]
fn high_frequency_reference_blocks_transmit() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted = 0;

    for i in 0..60 {
        let reference = sine_frame(3000.0, i);
        pipeline.feed_playback_reference(&reference);
        let capture = reference;
        let state = pipeline.process_capture_frame(&capture, true);
        if state.transmit_ready {
            transmitted += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted += 1;
        }
    }

    assert!(
        transmitted <= 2,
        "high-freq echo (3 kHz) should be blocked, transmitted {transmitted} frames"
    );
}

#[test]
fn feedback_loop_simulation_blocks_transmit() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let mut total_transmitted = 0;

    for i in 0..100 {
        let reference = sine_frame(440.0, i);
        pipeline.feed_playback_reference(&reference);
        let capture: [f32; FRAME_SIZE] = std::array::from_fn(|j| reference[j] * 0.7);
        let state = pipeline.process_capture_frame(&capture, true);
        if state.transmit_ready {
            total_transmitted += 1;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            total_transmitted += 1;
        }
    }

    assert!(
        total_transmitted <= 4,
        "feedback loop (capture=0.7*ref) should not transmit, got {total_transmitted}"
    );
}

#[test]
fn gate_disabled_still_blocks_far_end_dominant() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: false,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.05);
    let capture = constant_frame(0.06);
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted = 0;

    for _ in 0..40 {
        pipeline.feed_playback_reference(&reference);
        let state = pipeline.process_capture_frame(&capture, false);
        assert!(
            !state.transmit_ready,
            "far-end dominant must block even with gate disabled"
        );
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted += 1;
        }
    }

    assert!(transmitted <= 2, "open mic must not transmit far-end echo");
}

#[test]
fn screech_frequency_range_blocked() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];

    for freq in [2000.0, 3000.0, 4000.0] {
        pipeline.clear_pending_audio();
        let mut transmitted = 0;
        for i in 0..40 {
            let reference = sine_frame(freq, i);
            pipeline.feed_playback_reference(&reference);
            let capture = reference;
            let state = pipeline.process_capture_frame(&capture, true);
            if state.transmit_ready {
                transmitted += 1;
            }
            while pipeline.pop_transmit_frame(&mut out) {
                transmitted += 1;
            }
        }
        assert!(
            transmitted <= 2,
            "screech freq {freq} Hz: should block echo, transmitted {transmitted}"
        );
    }
}

#[test]
fn aec_residual_stays_blocked_with_speaker_safe() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted_after_converge = 0;

    for i in 0..120 {
        let ref_frame = sine_frame(500.0, i);
        pipeline.feed_playback_reference(&ref_frame);
        let capture: [f32; FRAME_SIZE] = std::array::from_fn(|j| ref_frame[j] * 0.5);
        let state = pipeline.process_capture_frame(&capture, true);
        if i >= 60 {
            if state.transmit_ready {
                transmitted_after_converge += 1;
            }
            while pipeline.pop_transmit_frame(&mut out) {
                transmitted_after_converge += 1;
            }
        }
    }

    assert!(
        transmitted_after_converge <= 4,
        "AEC residual (0.5*ref) should stay blocked: {transmitted_after_converge}"
    );
}

#[test]
fn feedback_detector_blocks_growing_coherent_capture() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: false,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.05);
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted = 0;
    let mut blocked_by_feedback = false;

    for i in 0..30 {
        pipeline.feed_playback_reference(&reference);
        let growth = 0.03 + (i as f32 * 0.003);
        let capture = constant_frame(growth);
        let state = pipeline.process_capture_frame(&capture, false);
        if !state.transmit_ready && i > 5 {
            blocked_by_feedback = true;
        }
        while pipeline.pop_transmit_frame(&mut out) {
            transmitted += 1;
        }
    }

    assert!(
        blocked_by_feedback || transmitted <= 6,
        "feedback detector should block or limit transmit when capture grows coherently"
    );
}

// ─── Ring buffer / reference desync / buildup ───────────────────────────────

#[test]
fn zero_reference_does_not_cause_divergence() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let zero_ref = constant_frame(0.0);
    let capture = constant_frame(0.04);
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..60 {
        pipeline.feed_playback_reference(&zero_ref);
        let _state = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            assert!(
                out.iter().all(|s| s.is_finite()),
                "zero reference must not produce NaN/Inf"
            );
        }
    }
}

#[test]
fn partial_reference_underrun_does_not_cause_divergence() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut partial_ref = [0.0; FRAME_SIZE];
    partial_ref[..200].fill(0.03);
    let capture = constant_frame(0.04);
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..40 {
        pipeline.feed_playback_reference(&partial_ref);
        let _state = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            assert!(
                out.iter().all(|s| s.is_finite()),
                "partial reference must not produce NaN/Inf"
            );
        }
    }
}

#[test]
fn reference_lag_desync_does_not_cause_buildup() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let mut ref_history: VecDeque<[f32; FRAME_SIZE]> = VecDeque::new();
    let silence = constant_frame(0.0);
    let reference = constant_frame(0.05);
    let mut out = [0.0; FRAME_SIZE];
    let mut total_transmitted = 0;

    for i in 0..80 {
        ref_history.push_back(reference);
        if ref_history.len() > 10 {
            ref_history.pop_front();
        }
        let ref_to_feed = ref_history.front().copied().unwrap_or(silence);
        pipeline.feed_playback_reference(&ref_to_feed);

        let capture = if i >= 5 {
            ref_history
                .get(ref_history.len().saturating_sub(6))
                .copied()
                .unwrap_or(silence)
        } else {
            silence
        };
        let _state = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            total_transmitted += 1;
            assert!(out.iter().all(|s| s.is_finite()));
        }
    }

    assert!(
        total_transmitted <= 20,
        "desync should not cause excessive transmit buildup: {total_transmitted}"
    );
}

#[test]
fn preroll_flush_drains_fully_no_stale_buildup() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut out = [0.0; FRAME_SIZE];

    for _ in 0..4 {
        pipeline.process_capture_frame(&alternating_frame(0.002), true);
    }
    let speech = alternating_frame(0.05);
    assert!(
        wait_until_speaking(&mut pipeline, &speech, true, 40),
        "precondition failed: speech should open gate and flush preroll"
    );

    let mut drained = 0;
    while pipeline.pop_transmit_frame(&mut out) {
        drained += 1;
        assert!(out.iter().all(|s| s.is_finite()));
    }

    assert!(
        drained >= 4,
        "preroll flush should drain buffered frames, got {drained}"
    );
    assert!(
        !pipeline.pop_transmit_frame(&mut out),
        "must not have stale frames after drain"
    );
}

#[test]
fn alternating_reference_burst_and_silence_stable() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let reference = constant_frame(0.05);
    let silence = constant_frame(0.0);
    let capture = constant_frame(0.06);
    let mut out = [0.0; FRAME_SIZE];
    let mut transmitted = 0;

    for cycle in 0..8 {
        if cycle % 2 == 0 {
            for _ in 0..5 {
                pipeline.feed_playback_reference(&reference);
                pipeline.process_capture_frame(&capture, true);
                while pipeline.pop_transmit_frame(&mut out) {
                    transmitted += 1;
                    assert!(out.iter().all(|s| s.is_finite()));
                }
            }
        } else {
            for _ in 0..5 {
                pipeline.feed_playback_reference(&silence);
                pipeline.process_capture_frame(&capture, true);
                while pipeline.pop_transmit_frame(&mut out) {
                    transmitted += 1;
                    assert!(out.iter().all(|s| s.is_finite()));
                }
            }
        }
    }

    assert!(
        transmitted <= 30,
        "burst/silence cycles should not cause excessive transmit: {transmitted}"
    );
}

#[test]
fn high_freq_capture_with_zero_reference_no_buzz_artifact() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        ..VoicePipelineConfig::default()
    });
    let zero_ref = constant_frame(0.0);
    let mut out = [0.0; FRAME_SIZE];

    for i in 0..50 {
        let capture = sine_frame(3000.0, i);
        pipeline.feed_playback_reference(&zero_ref);
        let _state = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            assert!(
                out.iter().all(|s| s.is_finite() && s.abs() <= 2.0),
                "high-freq + zero ref must not produce NaN/Inf or runaway gain"
            );
        }
    }
}

#[test]
fn double_talk_then_both_stop_no_periodic_artifacts() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: true,
        noise_suppression_amount: 0.5,
        vad_sensitivity: 1.0,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let mut max_rms = 0.0f32;
    let mut spike_count = 0;

    for i in 0..40 {
        let ref_a = sine_frame(440.0, i);
        let ref_b = sine_frame(660.0, i);
        let reference: [f32; FRAME_SIZE] = std::array::from_fn(|j| ref_a[j] * 0.4 + ref_b[j] * 0.4);
        pipeline.feed_playback_reference(&reference);
        let capture: [f32; FRAME_SIZE] =
            std::array::from_fn(|j| reference[j] * 0.5 + (j as f32 * 0.001).sin() * 0.02);
        let _ = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
            max_rms = max_rms.max(rms);
        }
    }

    let room_noise = 0.012f32;
    let mut prev_rms = 0.0f32;
    for _ in 0..80 {
        pipeline.feed_playback_reference(&constant_frame(0.0));
        let capture = constant_frame(room_noise);
        let _ = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
            if prev_rms > 0.001 && rms > prev_rms * 3.0 && rms > 0.02 {
                spike_count += 1;
            }
            prev_rms = rms;
            max_rms = max_rms.max(rms);
            assert!(out.iter().all(|s| s.is_finite()));
        }
    }

    assert!(
        spike_count <= 2,
        "post double-talk: no periodic spikes, got {spike_count} spikes"
    );
}

#[test]
fn ref_decay_smooth_transition() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        echo_cancellation: true,
        speaker_safe_mode: false,
        ..VoicePipelineConfig::default()
    });
    let mut out = [0.0; FRAME_SIZE];
    let capture = constant_frame(0.015);

    for i in 0..60 {
        let decay = if i < 30 { 1.0 - (i as f32 / 30.0) } else { 0.0 };
        let reference = constant_frame(0.05 * decay);
        pipeline.feed_playback_reference(&reference);
        let _ = pipeline.process_capture_frame(&capture, true);
        while pipeline.pop_transmit_frame(&mut out) {
            assert!(
                out.iter().all(|s| s.is_finite() && s.abs() < 2.0),
                "ref decay frame {i}: bounded output"
            );
        }
    }
}

// ─── Codec integration ──────────────────────────────────────────────────────

#[test]
fn capture_dsp_codec_integration() {
    let mut pipeline = VoicePipeline::new(config_speech_test());
    let mut enc = OpusEncoder::new().unwrap();
    let mut packet = vec![0u8; MAX_PACKET_SIZE];
    let mut buf = [0.0; FRAME_SIZE];
    let mut encoded_count = 0;

    for _ in 0..10 {
        let frame = alternating_frame(0.08);
        let _state = pipeline.process_capture_frame(&frame, true);
        while pipeline.pop_transmit_frame(&mut buf) {
            let len = enc.encode(&buf, &mut packet).unwrap();
            assert!(len > 0 && len <= MAX_PACKET_SIZE);
            encoded_count += 1;
        }
    }
    assert!(
        encoded_count > 0,
        "pipeline should produce encodable frames"
    );
}

#[test]
fn rapid_gate_toggle_no_buildup() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig::default());
    let mut out = [0.0; FRAME_SIZE];
    let speech = constant_frame(0.03);
    let silence = constant_frame(0.002);

    for _ in 0..5 {
        for _ in 0..3 {
            pipeline.process_capture_frame(&silence, true);
        }
        for _ in 0..4 {
            pipeline.process_capture_frame(&speech, true);
        }
        let mut drained = 0;
        while pipeline.pop_transmit_frame(&mut out) {
            drained += 1;
            assert!(out.iter().all(|s| s.is_finite()));
        }
        assert!(
            drained <= 8,
            "rapid toggle should not accumulate unbounded frames"
        );
    }
}

#[test]
fn fill_metrics_produces_valid_numbers_after_frames() {
    let mut pipeline = VoicePipeline::new(VoicePipelineConfig::default());
    let speech = constant_frame(0.05);
    for _ in 0..10 {
        pipeline.process_capture_frame(&speech, true);
    }
    let mut snapshot = UnitMetricsSnapshot::default();
    pipeline.fill_metrics(&mut snapshot, 5);
    assert!(
        snapshot.noise_suppressor.noise_floor.is_finite(),
        "NS noise_floor must be finite"
    );
    assert!(
        snapshot.agc.current_gain.is_finite(),
        "AGC current_gain must be finite"
    );
    assert!(
        snapshot.residual_echo.current_gain.is_finite(),
        "Echo gain must be finite"
    );
    let report = snapshot.format_units_section();
    assert!(report.starts_with("--- Units ---"));
    assert!(report.contains("NS:"));
    assert!(report.contains("AGC:"));
}
