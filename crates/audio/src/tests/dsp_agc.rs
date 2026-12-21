//! Unit tests for AGC (automatic gain control).

use crate::codec::FRAME_SIZE;
use crate::dsp::AutomaticGainControl;
use crate::utils::block_rms;

#[test]
fn agc_boosts_quiet_signal() {
    let mut agc = AutomaticGainControl::new(0.1);
    for _ in 0..50 {
        let mut frame = vec![0.01_f32; FRAME_SIZE];
        agc.adjust(&mut frame);
    }
    let mut frame = vec![0.01_f32; FRAME_SIZE];
    agc.adjust(&mut frame);
    let rms = block_rms(&frame);
    assert!(rms > 0.02, "AGC should boost quiet audio, got rms={rms}");
}

#[test]
fn agc_attenuates_loud_signal() {
    let mut agc = AutomaticGainControl::new(0.1);
    for _ in 0..50 {
        let mut frame = vec![0.5_f32; FRAME_SIZE];
        agc.adjust(&mut frame);
    }
    let mut frame = vec![0.5_f32; FRAME_SIZE];
    agc.adjust(&mut frame);
    let rms = block_rms(&frame);
    assert!(rms < 0.4, "AGC should attenuate loud audio, got rms={rms}");
}

#[test]
fn agc_near_silence_no_boost() {
    let mut agc = AutomaticGainControl::new(0.1);
    let near_silence = vec![0.0005_f32; FRAME_SIZE];
    let input_rms = block_rms(&near_silence);
    let mut frame = near_silence.clone();
    agc.adjust(&mut frame);
    let output_rms = block_rms(&frame);
    assert!(
        output_rms < input_rms * 2.5,
        "Near-silence should not be boosted: in={input_rms:.6} out={output_rms:.6}"
    );
}

#[test]
fn agc_clamp_no_clipping() {
    let mut agc = AutomaticGainControl::new(0.15);
    let loud: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.01).sin() * 2.0)
        .collect();
    let mut frame = loud;
    agc.adjust(&mut frame);
    assert!(
        frame.iter().all(|s| *s >= -1.0 && *s <= 1.0),
        "AGC must clamp output to [-1, 1]"
    );
}

#[test]
fn agc_target_level_behavior() {
    let mut agc_low = AutomaticGainControl::new(0.05);
    let mut agc_high = AutomaticGainControl::new(0.2);
    for _ in 0..80 {
        let mut frame = vec![0.03_f32; FRAME_SIZE];
        agc_low.adjust(&mut frame);
    }
    let mut frame_low = vec![0.03_f32; FRAME_SIZE];
    agc_low.adjust(&mut frame_low);

    for _ in 0..80 {
        let mut frame = vec![0.03_f32; FRAME_SIZE];
        agc_high.adjust(&mut frame);
    }
    let mut frame_high = vec![0.03_f32; FRAME_SIZE];
    agc_high.adjust(&mut frame_high);

    let rms_low = block_rms(&frame_low);
    let rms_high = block_rms(&frame_high);
    assert!(
        rms_low < rms_high,
        "Lower target (0.05) should yield lower output than higher (0.2): low={rms_low:.4} high={rms_high:.4}"
    );
}
