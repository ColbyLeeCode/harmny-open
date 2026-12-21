//! Unit tests for audio utils (block_rms, block_zcr, block_coherence).

use crate::utils::{block_coherence, block_rms, block_zcr};

#[test]
fn block_rms_empty_is_zero() {
    assert_eq!(block_rms(&[]), 0.0);
}

#[test]
fn block_rms_constant() {
    let block = [0.1_f32; 100];
    assert!((block_rms(&block) - 0.1).abs() < 1e-6);
}

#[test]
fn block_rms_sine_like() {
    let block: Vec<f32> = (0..100).map(|i| (i as f32 * 0.01).sin()).collect();
    let rms = block_rms(&block);
    assert!(rms > 0.0 && rms < 1.0);
}

#[test]
fn block_zcr_empty_or_single() {
    assert_eq!(block_zcr(&[]), 0.0);
    assert_eq!(block_zcr(&[1.0]), 0.0);
}

#[test]
fn block_zcr_constant_zero() {
    assert_eq!(block_zcr(&[0.5, 0.5]), 0.0);
}

#[test]
fn block_zcr_sine_lower_than_noise() {
    let sine: Vec<f32> = (0..160).map(|i| (i as f32 * 0.1).sin()).collect();
    let noise: Vec<f32> = (0..160)
        .map(|i| 0.01 * ((i * 17) % 13) as f32 - 0.06)
        .collect();
    let zcr_sine = block_zcr(&sine);
    let zcr_noise = block_zcr(&noise);
    assert!(zcr_sine < 0.25, "tone ZCR should be low, got {zcr_sine}");
    assert!(zcr_noise > zcr_sine, "noise ZCR should exceed tone");
}

#[test]
fn block_coherence_identical() {
    let a = [0.5, -0.3, 0.1, 0.0, 0.2];
    assert!((block_coherence(&a, &a) - 1.0).abs() < 1e-6);
}

#[test]
fn block_coherence_opposite() {
    let a = [0.5, -0.3, 0.1];
    let b: Vec<f32> = a.iter().map(|x| -x).collect();
    assert!((block_coherence(&a, &b) - 1.0).abs() < 1e-6);
}

#[test]
fn block_coherence_orthogonal() {
    let a = [1.0, 0.0, 0.0];
    let b = [0.0, 1.0, 0.0];
    assert!(block_coherence(&a, &b) < 1e-6);
}

#[test]
fn block_coherence_silence() {
    let a = [0.0; 10];
    let b = [0.1; 10];
    assert_eq!(block_coherence(&a, &b), 0.0);
}

/// Coherence for high-frequency content (screeching range). Feedback detection
/// relies on coherence; verify it works for 2–4 kHz sine waves.
#[test]
fn block_coherence_high_frequency_sine() {
    let sr = 48_000.0f32;
    let freq = 3000.0f32;
    let block: Vec<f32> = (0..960)
        .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / sr).sin() * 0.04)
        .collect();
    let scaled: Vec<f32> = block.iter().map(|s| s * 0.7).collect();
    let coh = block_coherence(&block, &scaled);
    assert!(
        coh > 0.99,
        "identical-phase high-freq sine should have coherence ~1.0, got {coh}"
    );
}

/// Coherence near zero when capture is uncorrelated (e.g. near-end speech vs ref).
#[test]
fn block_coherence_different_frequencies_low() {
    let sr = 48_000.0f32;
    let ref_block: Vec<f32> = (0..960)
        .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr).sin() * 0.04)
        .collect();
    let capture: Vec<f32> = (0..960)
        .map(|i| (2.0 * std::f32::consts::PI * 800.0 * i as f32 / sr).sin() * 0.04)
        .collect();
    let coh = block_coherence(&ref_block, &capture);
    assert!(
        coh < 0.5,
        "different-freq sines should have low coherence, got {coh}"
    );
}
