//! Unit tests for codec (Opus encode/decode, frame size).

use crate::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};

#[test]
fn encoder_creation() {
    assert!(OpusEncoder::new().is_ok());
}

#[test]
fn decoder_creation() {
    assert!(OpusDecoder::new().is_ok());
}

#[test]
fn encode_960_samples() {
    let mut enc = OpusEncoder::new().unwrap();
    let pcm: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.001).sin() * 0.3)
        .collect();
    let mut out = vec![0u8; MAX_PACKET_SIZE];
    let len = enc.encode(&pcm, &mut out).unwrap();
    assert!(len > 0, "encode should produce non-zero bytes");
    assert!(len <= MAX_PACKET_SIZE, "packet size ≤ MAX_PACKET_SIZE");
}

#[test]
fn decode_packet() {
    let mut enc = OpusEncoder::new().unwrap();
    let mut dec = OpusDecoder::new().unwrap();
    let pcm: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.001).sin() * 0.3)
        .collect();
    let mut packet = vec![0u8; MAX_PACKET_SIZE];
    let len = enc.encode(&pcm, &mut packet).unwrap();
    let mut decoded = vec![0.0f32; FRAME_SIZE];
    let n = dec.decode(&packet[..len], &mut decoded).unwrap();
    assert_eq!(n, FRAME_SIZE, "decode should return 960 samples");
}

#[test]
fn roundtrip_pcm() {
    let mut enc = OpusEncoder::new().unwrap();
    let mut dec = OpusDecoder::new().unwrap();
    let input: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| (i as f32 * 0.002).sin() * 0.25)
        .collect();
    let input_rms = input.iter().map(|s| s * s).sum::<f32>() / input.len() as f32;
    let input_rms = input_rms.sqrt();

    let mut packet = vec![0u8; MAX_PACKET_SIZE];
    let len = enc.encode(&input, &mut packet).unwrap();
    let mut decoded = vec![0.0f32; FRAME_SIZE];
    dec.decode(&packet[..len], &mut decoded).unwrap();

    let diff_rms: f32 = input
        .iter()
        .zip(&decoded)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        / FRAME_SIZE as f32;
    let diff_rms = diff_rms.sqrt();
    assert!(
        diff_rms < input_rms * 1.0,
        "roundtrip: decoded ≈ input, diff_rms={diff_rms:.4} input_rms={input_rms:.4}"
    );
}

#[test]
fn silence_roundtrip() {
    let mut enc = OpusEncoder::new().unwrap();
    let mut dec = OpusDecoder::new().unwrap();
    let silent = vec![0.0f32; FRAME_SIZE];
    let mut packet = vec![0u8; MAX_PACKET_SIZE];
    let len = enc.encode(&silent, &mut packet).unwrap();
    let mut decoded = vec![1.0f32; FRAME_SIZE];
    dec.decode(&packet[..len], &mut decoded).unwrap();
    let out_rms: f32 = (decoded.iter().map(|s| s * s).sum::<f32>() / decoded.len() as f32).sqrt();
    assert!(
        out_rms < 0.01,
        "silence roundtrip: output near-silent, got rms={out_rms:.4}"
    );
}

#[test]
fn max_packet_size() {
    let mut enc = OpusEncoder::new().unwrap();
    let loud: Vec<f32> = (0..FRAME_SIZE).map(|i| (i as f32 * 0.05).sin()).collect();
    let mut out = vec![0u8; MAX_PACKET_SIZE];
    let len = enc.encode(&loud, &mut out).unwrap();
    assert!(
        len <= MAX_PACKET_SIZE,
        "output len {len} must be ≤ MAX_PACKET_SIZE"
    );
}

#[test]
fn fec_recovery_produces_valid_output() {
    let mut enc = OpusEncoder::new().unwrap();
    let mut dec = OpusDecoder::new().unwrap();
    let freq = 400.0_f32;
    let sr = 48000.0_f32;
    let mut packets = Vec::new();

    for i in 0..5 {
        let start = i * FRAME_SIZE;
        let pcm: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / sr;
                (2.0 * std::f32::consts::PI * freq * t).sin() * 0.3
            })
            .collect();
        let mut pkt = vec![0u8; MAX_PACKET_SIZE];
        let len = enc.encode(&pcm, &mut pkt).unwrap();
        packets.push(pkt[..len].to_vec());
    }

    // Decode first two packets normally to prime the decoder.
    let mut out = vec![0.0f32; FRAME_SIZE];
    dec.decode(&packets[0], &mut out).unwrap();
    dec.decode(&packets[1], &mut out).unwrap();

    // Simulate loss of packet 2 — recover it from packet 3's FEC data.
    let fec_samples = dec.decode_fec(&packets[3], &mut out).unwrap();
    assert_eq!(fec_samples, FRAME_SIZE);
    assert!(
        out.iter().all(|s| s.is_finite()),
        "FEC-recovered frame must be finite"
    );

    // Normal decode of packet 3 should still work after FEC.
    let samples = dec.decode(&packets[3], &mut out).unwrap();
    assert_eq!(samples, FRAME_SIZE);
}

#[test]
fn plc_produces_finite_output() {
    let mut enc = OpusEncoder::new().unwrap();
    let mut dec = OpusDecoder::new().unwrap();

    // Prime the decoder with a few real frames.
    for i in 0..3 {
        let start = i * FRAME_SIZE;
        let pcm: Vec<f32> = (0..FRAME_SIZE)
            .map(|j| {
                let t = (start + j) as f32 / 48000.0;
                (2.0 * std::f32::consts::PI * 300.0 * t).sin() * 0.25
            })
            .collect();
        let mut pkt = vec![0u8; MAX_PACKET_SIZE];
        let len = enc.encode(&pcm, &mut pkt).unwrap();
        let mut out = vec![0.0f32; FRAME_SIZE];
        dec.decode(&pkt[..len], &mut out).unwrap();
    }

    // PLC: synthesize a frame with no packet.
    let mut plc_out = vec![0.0f32; FRAME_SIZE];
    let samples = dec.decode_plc(&mut plc_out).unwrap();
    assert_eq!(samples, FRAME_SIZE);
    assert!(
        plc_out.iter().all(|s| s.is_finite()),
        "PLC output must be finite"
    );
    let rms = (plc_out.iter().map(|s| s * s).sum::<f32>() / FRAME_SIZE as f32).sqrt();
    assert!(
        rms > 1e-5,
        "PLC should synthesize continuation, not silence (rms={rms})"
    );
}
