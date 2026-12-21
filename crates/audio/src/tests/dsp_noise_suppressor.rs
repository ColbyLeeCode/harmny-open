//! Unit tests for the FFT-based spectral noise suppressor.

use crate::codec::FRAME_SIZE;
use crate::dsp::NoiseSuppressor;
use crate::utils::block_rms;

// ─── Core behavioral tests ─────────────────────────────────────────────────

#[test]
fn noise_suppressor_reduces_low_level() {
    let mut ns = NoiseSuppressor::new(0.8);
    for _ in 0..100 {
        let mut frame = vec![0.002_f32; FRAME_SIZE];
        ns.suppress(&mut frame);
    }
    let mut frame = vec![0.002_f32; FRAME_SIZE];
    ns.suppress(&mut frame);
    let rms = block_rms(&frame);
    assert!(rms < 0.002, "NS should reduce noise, got rms={rms}");
}

#[test]
fn noise_suppressor_preserves_loud_speech() {
    let mut ns = NoiseSuppressor::new(0.85);
    let sample_rate = 48000.0_f32;
    let noise_freq = 200.0_f32;

    for i in 0..30 {
        let start = i * FRAME_SIZE;
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * noise_freq * t).sin() * 0.01
            })
            .collect();
        ns.suppress(&mut frame);
    }

    let speech_freq = 400.0_f32;
    let mut out_rms = 0.0;
    let mut in_rms = 0.0;
    for i in 0..10 {
        let start = (30 + i) * FRAME_SIZE;
        let loud: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * speech_freq * t).sin() * 0.3
            })
            .collect();
        in_rms = block_rms(&loud);
        let mut frame = loud;
        ns.suppress(&mut frame);
        out_rms = block_rms(&frame);
    }
    assert!(
        out_rms > in_rms * 0.3,
        "Loud speech should be substantially preserved: expected {in_rms:.4}, got {out_rms:.4}"
    );
}

#[test]
fn noise_suppressor_strength_0_passthrough() {
    let mut ns = NoiseSuppressor::new(0.0);
    let input: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.01).sin() * 0.1)
        .collect();
    let expected_rms = block_rms(&input);
    let mut frame = input.clone();
    ns.suppress(&mut frame);
    let out_rms = block_rms(&frame);
    assert!(
        (out_rms - expected_rms).abs() < expected_rms * 0.05,
        "Strength 0: output ≈ input, expected rms {expected_rms:.4}, got {out_rms:.4}"
    );
}

#[test]
fn noise_suppressor_strength_1_max_suppression() {
    let mut ns = NoiseSuppressor::new(1.0);
    for _ in 0..100 {
        let mut frame = vec![0.003_f32; FRAME_SIZE];
        ns.suppress(&mut frame);
    }
    let mut frame = vec![0.003_f32; FRAME_SIZE];
    ns.suppress(&mut frame);
    let rms = block_rms(&frame);
    assert!(
        rms < 0.002,
        "Strength 1: strong attenuation for noise, got rms={rms}"
    );
}

#[test]
fn noise_suppressor_no_nan_inf() {
    let mut ns = NoiseSuppressor::new(0.9);
    for _ in 0..50 {
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|i| ((i as f32 * 0.02).sin() * 0.05 + 0.001 * (i % 7) as f32))
            .collect();
        ns.suppress(&mut frame);
        assert!(
            frame.iter().all(|s| s.is_finite()),
            "All outputs must be finite"
        );
    }
}

// ─── Artifact detection ─────────────────────────────────────────────────────

fn max_sample_discontinuity(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0f32, f32::max)
}

#[test]
fn noise_suppressor_no_excessive_discontinuity() {
    let mut ns = NoiseSuppressor::new(0.7);
    for _ in 0..20 {
        let mut priming = vec![0.003_f32; FRAME_SIZE];
        ns.suppress(&mut priming);
    }
    let input: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.01).sin() * 0.02)
        .collect();
    let input_disc = max_sample_discontinuity(&input);
    let mut frame = input.clone();
    ns.suppress(&mut frame);
    let out_disc = max_sample_discontinuity(&frame);
    let ratio = out_disc / input_disc.max(1e-8);
    const RATIO_THRESHOLD: f32 = 10.0;
    eprintln!(
        "[ns_discontinuity] in_disc={:.6} out_disc={:.6} ratio={:.2} (threshold<{:.0}) {}",
        input_disc,
        out_disc,
        ratio,
        RATIO_THRESHOLD,
        if ratio < RATIO_THRESHOLD {
            "OK"
        } else {
            "FAIL"
        }
    );
    assert!(
        ratio < RATIO_THRESHOLD,
        "NS should not introduce extreme discontinuities; in={input_disc:.6} out={out_disc:.6} ratio={ratio:.2}"
    );
}

#[test]
fn noise_suppressor_no_gain_pump_on_constant_noise() {
    let mut ns = NoiseSuppressor::new(0.85);
    let noise: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| ((i as f32 * 0.017).sin() * 0.006 + 0.001))
        .collect();

    let mut rms_seq = Vec::with_capacity(80);
    for _ in 0..80 {
        let mut frame = noise.clone();
        ns.suppress(&mut frame);
        rms_seq.push(block_rms(&frame));
    }

    // After convergence, check last 40 frames for stability.
    let tail = &rms_seq[40..];
    let mean: f32 = tail.iter().sum::<f32>() / tail.len() as f32;
    let variance: f32 = tail.iter().map(|r| (r - mean).powi(2)).sum::<f32>() / tail.len() as f32;

    const VAR_RATIO_THRESHOLD: f32 = 0.5;
    let var_threshold = mean * mean * VAR_RATIO_THRESHOLD;
    let pass = variance < var_threshold;
    eprintln!(
        "[ns_gain_pump] variance={:.8} mean={:.6} (threshold var<{:.8}) {}",
        variance,
        mean,
        var_threshold,
        if pass { "OK" } else { "FAIL" }
    );
    assert!(
        variance < var_threshold,
        "Frame-to-frame RMS should not oscillate; var={variance:.8} mean={mean:.6}"
    );
}

// ─── Spectral-specific tests ────────────────────────────────────────────────

#[test]
fn min_gain_floor_at_strength_1() {
    let mut ns = NoiseSuppressor::new(1.0);
    for _ in 0..100 {
        let mut frame = vec![0.002_f32; FRAME_SIZE];
        ns.suppress(&mut frame);
    }
    let tone: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.02).sin() * 0.02)
        .collect();
    let mut frame = tone.clone();
    ns.suppress(&mut frame);
    let rms = block_rms(&frame);
    assert!(
        rms > 1e-5,
        "Min gain floor: output must not be silent, got rms={rms}"
    );
}

#[test]
fn constant_tone_no_pump() {
    let mut ns = NoiseSuppressor::new(1.0);
    let freq = 200.0_f32;
    let sample_rate = 48000.0_f32;
    let frames_per_sec = (sample_rate / FRAME_SIZE as f32) as usize;
    let num_frames = frames_per_sec;
    let mut rms_seq = Vec::with_capacity(num_frames);
    for i in 0..num_frames {
        let start = i * FRAME_SIZE;
        let frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * freq * t).sin() * 0.03
            })
            .collect();
        let mut f = frame;
        ns.suppress(&mut f);
        rms_seq.push(block_rms(&f));
    }
    // Check stability after convergence (last half).
    let half = rms_seq.len() / 2;
    let tail = &rms_seq[half..];
    let mean: f32 = tail.iter().sum::<f32>() / tail.len() as f32;
    let variance: f32 = tail.iter().map(|r| (r - mean).powi(2)).sum::<f32>() / tail.len() as f32;
    let std = variance.sqrt();
    let cv = if mean > 1e-9 { std / mean } else { 0.0 };
    assert!(
        cv < 0.5,
        "Constant tone: coefficient of variation must be < 0.5, got cv={cv:.3}"
    );
}

#[test]
fn gain_smoothing_ramp() {
    let mut ns = NoiseSuppressor::new(0.9);
    for _ in 0..50 {
        let mut frame = vec![0.002_f32; FRAME_SIZE];
        ns.suppress(&mut frame);
    }

    let loud: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.01).sin() * 0.15)
        .collect();

    let mut rms_before = Vec::new();
    let mut rms_after = Vec::new();
    for i in 0..8 {
        let mut frame = if i < 2 {
            vec![0.002_f32; FRAME_SIZE]
        } else {
            loud.clone()
        };
        let r_before = block_rms(&frame);
        ns.suppress(&mut frame);
        let r_after = block_rms(&frame);
        rms_before.push(r_before);
        rms_after.push(r_after);
    }

    // After the transition from quiet→loud, the output should ramp up over
    // several frames rather than jumping instantly.
    let ratio_first_loud = rms_after[2] / rms_before[2].max(1e-9);
    let ratio_last_loud = rms_after[7] / rms_before[7].max(1e-9);
    assert!(
        ratio_last_loud >= ratio_first_loud * 0.8,
        "Gain should ramp smoothly; first={ratio_first_loud:.3} last={ratio_last_loud:.3}"
    );
}

/// Narrowband noise at 120 Hz (hum) should be suppressed while a 1 kHz tone
/// is preserved. This is the primary advantage of spectral vs time-domain NS.
#[test]
fn narrowband_hum_suppressed_tone_preserved() {
    let mut ns = NoiseSuppressor::new(0.9);
    let sample_rate = 48000.0_f32;
    let hum_freq = 120.0_f32;
    let tone_freq = 1000.0_f32;

    for i in 0..80 {
        let start = i * FRAME_SIZE;
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                (2.0 * std::f32::consts::PI * hum_freq * t).sin() * 0.01
            })
            .collect();
        ns.suppress(&mut frame);
    }

    // Feed multiple frames of hum+tone so the gains can settle.
    let mut output_rms = 0.0;
    let mut input_rms = 0.0;
    for i in 0..15 {
        let start = (80 + i) * FRAME_SIZE;
        let hum_plus_tone: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sample_rate;
                let hum = (2.0 * std::f32::consts::PI * hum_freq * t).sin() * 0.01;
                let tone = (2.0 * std::f32::consts::PI * tone_freq * t).sin() * 0.05;
                hum + tone
            })
            .collect();

        input_rms = block_rms(&hum_plus_tone);
        let mut frame = hum_plus_tone;
        ns.suppress(&mut frame);
        output_rms = block_rms(&frame);
        assert!(
            frame.iter().all(|s| s.is_finite()),
            "All outputs must be finite"
        );
    }

    assert!(
        output_rms > input_rms * 0.15,
        "Tone should survive spectral NS; input={input_rms:.4} output={output_rms:.4}"
    );
}

/// After convergence, stationary noise should be deeply suppressed by the
/// noise gate — residual RMS should be negligible.
#[test]
fn noise_gate_eliminates_stationary_hiss() {
    let mut ns = NoiseSuppressor::new(1.0);
    let hiss: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| ((i as f32 * 0.037).sin() * 0.003 + 0.001))
        .collect();

    for _ in 0..120 {
        let mut frame = hiss.clone();
        ns.suppress(&mut frame);
    }

    let mut frame = hiss.clone();
    ns.suppress(&mut frame);
    let rms = block_rms(&frame);
    assert!(
        rms < 5e-4,
        "Stationary noise should be gated to near-silence, got rms={rms}"
    );
}

/// COLA reconstruction test: with strength=0 (passthrough), output ≈ input.
#[test]
fn cola_reconstruction_accuracy() {
    let mut ns = NoiseSuppressor::new(0.0);
    let input: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.005).sin() * 0.1)
        .collect();
    let input_rms = block_rms(&input);
    let mut frame = input.clone();
    ns.suppress(&mut frame);
    let output_rms = block_rms(&frame);
    let error = (output_rms - input_rms).abs() / input_rms.max(1e-9);
    assert!(
        error < 0.05,
        "COLA passthrough error should be < 5%, got {:.1}%",
        error * 100.0
    );
}

/// Metrics should report sensible values after processing.
#[test]
fn metrics_report_sensible_values() {
    let mut ns = NoiseSuppressor::new(0.7);
    for _ in 0..30 {
        let mut frame: Vec<f32> = (0..FRAME_SIZE)
            .map(|i| (i as f32 * 0.01).sin() * 0.05)
            .collect();
        ns.suppress(&mut frame);
    }
    let m = ns.metrics();
    assert!(m.noise_floor >= 0.0 && m.noise_floor.is_finite());
    assert!(m.signal_level >= 0.0 && m.signal_level.is_finite());
    assert!(m.snr >= 0.0 && m.snr.is_finite());
    assert!(m.effective_gain >= 0.0 && m.effective_gain <= 1.0);
    assert!((m.strength - 0.7).abs() < 1e-6);
}
