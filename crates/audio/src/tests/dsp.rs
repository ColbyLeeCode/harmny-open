//! Unit tests for the DSP pipeline: ref buffer, AEC, and full pipeline.

use crate::codec::FRAME_SIZE;
use crate::dsp::{
    AcousticEchoCanceller, DspConfig, DspPipeline, PlaybackProcessor, ReferenceRingBuffer,
    REF_BUF_CAPACITY,
};
use crate::utils::block_rms;

#[test]
fn pipeline_processes_frame() {
    let mut pipe = DspPipeline::new(DspConfig::default());
    let ref_frame = vec![0.0f32; FRAME_SIZE];
    pipe.feed_reference(&ref_frame);
    let mut frame = vec![0.05_f32; FRAME_SIZE];
    pipe.process(&mut frame);
    assert!(frame.iter().all(|s| s.is_finite()));
}

#[test]
fn ref_ring_buffer_roundtrip() {
    let mut buf = ReferenceRingBuffer::new();
    let data = [1.0, 2.0, 3.0];
    buf.write(&data);
    assert_eq!(buf.available(), 3);
    let mut out = [0.0; 3];
    let n = buf.read(&mut out);
    assert_eq!(n, 3);
    assert_eq!(out, data);
}

#[test]
fn ref_ring_buffer_overwrite_keeps_newest_samples() {
    let mut buf = ReferenceRingBuffer::new();
    let input: Vec<f32> = (0..(REF_BUF_CAPACITY + 4)).map(|i| i as f32).collect();
    buf.write(&input);

    assert_eq!(buf.available(), REF_BUF_CAPACITY);

    let mut out = vec![0.0; REF_BUF_CAPACITY];
    let n = buf.read(&mut out);
    assert_eq!(n, REF_BUF_CAPACITY);

    let expected: Vec<f32> = input[input.len() - REF_BUF_CAPACITY..].to_vec();
    assert_eq!(out, expected);
}

/// Read when buffer has fewer samples than requested (underrun). Tail must
/// be zero-filled. This simulates playback callback lag vs capture rate.
#[test]
fn ref_ring_buffer_read_underrun_zero_fills_tail() {
    let mut buf = ReferenceRingBuffer::new();
    let partial: Vec<f32> = (0..200).map(|i| (i + 1) as f32).collect();
    buf.write(&partial);
    assert_eq!(buf.available(), 200);

    let mut out = vec![-1.0; FRAME_SIZE];
    let n = buf.read(&mut out);
    assert_eq!(n, 200);
    assert_eq!(&out[0..200], &partial[..]);
    assert!(
        out[200..].iter().all(|&s| s == 0.0),
        "tail must be zero-filled, got {:?}",
        &out[200..210]
    );
    assert_eq!(buf.available(), 0);
}

/// Read when buffer is empty returns zeros. Prevents feeding garbage to AEC.
#[test]
fn ref_ring_buffer_read_when_empty_returns_zeros() {
    let mut buf = ReferenceRingBuffer::new();
    let mut out = vec![1.0; FRAME_SIZE];
    let n = buf.read(&mut out);
    assert_eq!(n, 0);
    assert!(out.iter().all(|&s| s == 0.0));
}

/// Variable-sized writes (like real playback callbacks: 128, 256, 512).
/// Read FRAME_SIZE each time; verify no corruption after overflow.
#[test]
fn ref_ring_buffer_variable_write_sizes() {
    let mut buf = ReferenceRingBuffer::new();
    let mut sample: f32 = 0.0;
    for _ in 0..50 {
        let chunk: Vec<f32> = (0..256)
            .map(|_| {
                sample += 1.0;
                sample
            })
            .collect();
        buf.write(&chunk);
    }
    let avail = buf.available();
    assert!(
        avail >= FRAME_SIZE,
        "should have at least one frame after 50*256 writes"
    );

    let mut out = vec![0.0; FRAME_SIZE];
    let n = buf.read(&mut out);
    assert_eq!(n, FRAME_SIZE);
    assert!(out.iter().all(|&s| s.is_finite() && s > 0.0));
}

/// Rapid overflow: write 2x capacity then read. Should not panic, should
/// return newest samples (oldest were dropped).
#[test]
fn ref_ring_buffer_overflow_drops_oldest() {
    let mut buf = ReferenceRingBuffer::new();
    let marker = 999.0f32;
    let old_data: Vec<f32> = (0..REF_BUF_CAPACITY).map(|_| 1.0).collect();
    let new_data: Vec<f32> = (0..REF_BUF_CAPACITY).map(|_| marker).collect();
    buf.write(&old_data);
    buf.write(&new_data);
    assert_eq!(buf.available(), REF_BUF_CAPACITY);

    let mut out = vec![0.0; REF_BUF_CAPACITY];
    let n = buf.read(&mut out);
    assert_eq!(n, REF_BUF_CAPACITY);
    assert!(
        out.iter().all(|&s| (s - marker).abs() < 1e-6),
        "overflow should keep newest samples, got mix of old/new"
    );
}

fn sine_frame(freq_hz: f32, frame_idx: usize) -> Vec<f32> {
    let sr = 48_000.0f32;
    let offset = frame_idx * FRAME_SIZE;
    (0..FRAME_SIZE)
        .map(|i| {
            let t = (offset + i) as f32 / sr;
            (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.5
        })
        .collect()
}

#[test]
fn aec_preserves_near_end() {
    let mut aec = AcousticEchoCanceller::new(5);
    let silence = vec![0.0f32; FRAME_SIZE];

    for i in 0..20 {
        aec.feed_reference(&silence);
        let mut mic = sine_frame(300.0, i);
        let before_rms = block_rms(&mic);
        aec.cancel(&mut mic, 0.0);
        let after_rms = block_rms(&mic);
        if i > 2 {
            assert!(
                after_rms > before_rms * 0.8,
                "frame {i}: near-end attenuated too much ({before_rms:.4} → {after_rms:.4})"
            );
        }
    }
}

#[test]
fn aec_cancels_known_echo() {
    let mut aec = AcousticEchoCanceller::new(5);
    let num_frames = 200;

    let mut last_erle_db = 0.0f32;
    for i in 0..num_frames {
        let reference = sine_frame(440.0, i);
        aec.feed_reference(&reference);

        let mut mic: Vec<f32> = reference.iter().map(|&s| s * 0.6).collect();
        let echo_rms = block_rms(&mic);
        aec.cancel(&mut mic, 1.0);
        let residual_rms = block_rms(&mic);

        if echo_rms > 1e-6 {
            last_erle_db = 20.0 * (echo_rms / residual_rms.max(1e-12)).log10();
        }
    }
    assert!(
        last_erle_db > 10.0,
        "ERLE should be >10 dB after convergence, got {last_erle_db:.1} dB"
    );
}

#[test]
fn pbfdaf_convergence_with_delay() {
    let mut aec = AcousticEchoCanceller::new(5);
    let num_frames = 300;

    let mut prev_ref = vec![0.0f32; FRAME_SIZE];
    let mut last_erle_db = 0.0f32;

    for i in 0..num_frames {
        let reference = sine_frame(350.0, i);
        aec.feed_reference(&reference);

        let mut mic: Vec<f32> = prev_ref.iter().map(|&s| s * 0.5).collect();
        let echo_rms = block_rms(&mic);
        aec.cancel(&mut mic, 1.0);
        let residual_rms = block_rms(&mic);

        if echo_rms > 1e-6 {
            last_erle_db = 20.0 * (echo_rms / residual_rms.max(1e-12)).log10();
        }
        prev_ref = reference;
    }
    assert!(
        last_erle_db >= 0.0,
        "AEC should not diverge with delayed echo, got {last_erle_db:.1} dB"
    );
}

/// Double-talk: ref + near-end speech with low coherence. AEC should freeze
/// adaptation and pass near-end through (not cancel it as echo).
#[test]
fn aec_double_talk_preserves_near_end() {
    let mut aec = AcousticEchoCanceller::new(5);
    let mut last_preservation_ratio = 0.0f32;

    for i in 0..50 {
        let reference = sine_frame(440.0, i);
        aec.feed_reference(&reference);

        // Mic = echo (0.3) + near-end speech (0.08 at 300 Hz, different from ref)
        let near_end: Vec<f32> = sine_frame(300.0, i + 100)
            .iter()
            .map(|&s| s * 0.4)
            .collect();
        let mut mic: Vec<f32> = reference
            .iter()
            .zip(&near_end)
            .map(|(r, n)| r * 0.3 + n)
            .collect();

        let before_rms = block_rms(&mic);
        aec.cancel(&mut mic, 0.5); // Low coherence = double-talk, freeze adaptation
        let after_rms = block_rms(&mic);

        if before_rms > 1e-6 {
            last_preservation_ratio = after_rms / before_rms;
        }
    }
    // Near-end should be largely preserved (not cancelled). Allow some reduction.
    assert!(
        last_preservation_ratio > 0.5,
        "Double-talk: near-end should be preserved, got ratio {last_preservation_ratio:.3}"
    );
}

/// High-frequency echo (2–4 kHz, screeching range). AEC should not amplify;
/// some cancellation is expected. High-freq convergence can be slower than low-freq.
#[test]
fn aec_high_frequency_echo_does_not_amplify() {
    let mut aec = AcousticEchoCanceller::new(5);
    let num_frames = 200;
    let mut last_erle_db = 0.0f32;

    for i in 0..num_frames {
        let reference = sine_frame(3200.0, i);
        aec.feed_reference(&reference);

        let mut mic: Vec<f32> = reference.iter().map(|&s| s * 0.6).collect();
        let echo_rms = block_rms(&mic);
        aec.cancel(&mut mic, 1.0);
        let residual_rms = block_rms(&mic);

        if echo_rms > 1e-6 {
            last_erle_db = 20.0 * (echo_rms / residual_rms.max(1e-12)).log10();
        }
    }
    assert!(
        last_erle_db >= 0.0,
        "AEC must not amplify high-freq echo (3.2 kHz), ERLE got {last_erle_db:.1} dB"
    );
}

// ─── Artifact detection helpers (for cracking/heartbeat debugging) ────────

fn max_sample_discontinuity(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0f32, f32::max)
}

/// AEC + residual echo must not introduce excessive sample-to-sample discontinuities
/// (voice cracking). Speech-like input should produce smooth output.
#[test]
fn aec_no_voice_cracking_on_speech() {
    let mut config = DspConfig::default();
    config.aec_enabled = true;
    config.noise_suppression_enabled = false;
    config.agc_enabled = false;
    let mut pipe = DspPipeline::new(config);

    let silence = vec![0.0f32; FRAME_SIZE];
    for _ in 0..10 {
        pipe.feed_reference(&silence);
    }

    let mut max_disc = 0.0f32;
    for i in 0..50 {
        let reference = sine_frame(440.0, i);
        let near_end = sine_frame(350.0, i + 10);
        let mut cap = Vec::with_capacity(FRAME_SIZE);
        for j in 0..FRAME_SIZE {
            cap.push(reference[j] * 0.2 + near_end[j] * 0.15);
        }
        pipe.feed_reference(&reference);
        pipe.preprocess_capture(&mut cap);
        let d = max_sample_discontinuity(&cap);
        max_disc = max_disc.max(d);
    }
    const THRESHOLD: f32 = 0.25;
    eprintln!(
        "[aec_no_voice_cracking] max_sample_discontinuity={:.4} (threshold={:.2}) {}",
        max_disc,
        THRESHOLD,
        if max_disc < THRESHOLD { "OK" } else { "FAIL" }
    );
    assert!(
        max_disc < THRESHOLD,
        "AEC output should not have excessive discontinuities (cracking), max delta={max_disc:.4}"
    );
}

/// Ref silent + noisy capture: residual echo gain should not oscillate at ~50 Hz
/// (electronic heartbeat). doc: ResidualEchoSuppressor mentions this case.
#[test]
fn aec_no_heartbeat_on_silent_ref_noisy_capture() {
    let mut config = DspConfig::default();
    config.aec_enabled = true;
    config.noise_suppression_enabled = false;
    config.agc_enabled = false;
    let mut pipe = DspPipeline::new(config);

    // Prime with ref+echo, then switch to ref=silence + constant capture
    for i in 0..30 {
        let ref_frame = sine_frame(440.0, i);
        let mut cap: Vec<f32> = ref_frame.iter().map(|s| s * 0.3).collect();
        pipe.feed_reference(&ref_frame);
        pipe.preprocess_capture(&mut cap);
    }

    let silence = vec![0.0f32; FRAME_SIZE];
    let room_noise: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| ((i as f32 * 0.013).sin() * 0.008 + 0.002 * (i % 5) as f32))
        .collect();

    let mut rms_seq = Vec::with_capacity(60);
    for _ in 0..60 {
        pipe.feed_reference(&silence);
        let mut cap = room_noise.clone();
        pipe.preprocess_capture(&mut cap);
        rms_seq.push(block_rms(&cap));
    }

    let mean_rms: f32 = rms_seq.iter().sum::<f32>() / rms_seq.len() as f32;
    let variance: f32 = rms_seq
        .iter()
        .map(|r| (r - mean_rms) * (r - mean_rms))
        .sum::<f32>()
        / rms_seq.len() as f32;

    const VAR_RATIO_THRESHOLD: f32 = 0.2;
    let var_threshold = mean_rms * mean_rms * VAR_RATIO_THRESHOLD;
    let pass = variance < var_threshold;
    eprintln!(
        "[aec_no_heartbeat] variance={:.6} mean_rms={:.6} (threshold var<{:.6}) {}",
        variance,
        mean_rms,
        var_threshold,
        if pass { "OK" } else { "FAIL" }
    );
    assert!(
        variance < var_threshold,
        "Output RMS should not oscillate strongly (heartbeat); var={variance:.6} mean={mean_rms:.6}"
    );
}

/// Full pipeline with AEC: high-freq reference+echo should produce low residual.
/// Helps verify feedback path (AEC → residual echo → NS) reduces screech.
#[test]
fn pipeline_reduces_high_freq_echo_residual() {
    let mut config = DspConfig::default();
    config.aec_enabled = true;
    let mut pipe = DspPipeline::new(config);
    let mut out_rms = 0.0f32;

    for i in 0..80 {
        let reference = sine_frame(3500.0, i);
        pipe.feed_reference(&reference);

        let mut capture: Vec<f32> = reference.iter().map(|&s| s * 0.5).collect();
        let before_rms = block_rms(&capture);
        pipe.preprocess_capture(&mut capture);
        let after_rms = block_rms(&capture);
        out_rms = after_rms;

        if before_rms > 1e-6 && i > 10 {
            let erle_db = 20.0 * (before_rms / after_rms.max(1e-12)).log10();
            assert!(
                erle_db >= -3.0,
                "AEC should not amplify, frame {i} erle={erle_db:.1} dB"
            );
        }
    }
    assert!(
        out_rms < 0.03,
        "High-freq echo residual should be suppressed, got rms={out_rms:.4}"
    );
}

// ─── PlaybackProcessor tests ────────────────────────────────────────────────

#[test]
fn playback_processor_reduces_low_level_noise() {
    let mut proc = PlaybackProcessor::new();
    let noise: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| ((i as f32 * 0.037).sin() * 0.003 + 0.001))
        .collect();

    for _ in 0..100 {
        let mut frame = noise.clone();
        proc.process(&mut frame);
    }

    let mut frame = noise.clone();
    proc.process(&mut frame);
    let rms = block_rms(&frame);
    assert!(
        rms < 0.002,
        "PlaybackProcessor should reduce low-level noise, got rms={rms}"
    );
}

#[test]
fn playback_processor_preserves_speech() {
    let mut proc = PlaybackProcessor::new();
    let sample_rate = 48000.0_f32;
    let freq = 400.0_f32;

    for i in 0..20 {
        let start = i * FRAME_SIZE;
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * freq * t).sin() * 0.003
            })
            .collect();
        proc.process(&mut frame);
    }

    let mut out_rms = 0.0;
    let mut in_rms = 0.0;
    for i in 0..10 {
        let start = (20 + i) * FRAME_SIZE;
        let speech: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * freq * t).sin() * 0.25
            })
            .collect();
        in_rms = block_rms(&speech);
        let mut frame = speech;
        proc.process(&mut frame);
        out_rms = block_rms(&frame);
    }
    assert!(
        out_rms > in_rms * 0.3,
        "PlaybackProcessor should preserve speech: in={in_rms:.4} out={out_rms:.4}"
    );
}

#[test]
fn playback_processor_no_nan_inf() {
    let mut proc = PlaybackProcessor::new();
    for _ in 0..30 {
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|i| ((i as f32 * 0.02).sin() * 0.05))
            .collect();
        proc.process(&mut frame);
        assert!(
            frame.iter().all(|s| s.is_finite()),
            "All PlaybackProcessor outputs must be finite"
        );
    }
}
