//! Synthetic media path only. No microphone, speaker, public relay or STUN traffic.
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_e2ee::frame::{FrameCryptor, FrameDecryptor};
use std::{net::UdpSocket, time::Duration};

#[test]
fn encrypted_opus_round_trips_in_both_directions() -> anyhow::Result<()> {
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    for (sender, receiver, id, hz) in [(&a, &b, 1, 440.0), (&b, &a, 2, 660.0)] {
        receiver.set_read_timeout(Some(Duration::from_secs(2)))?;
        let key = [id; 32];
        let mut seal = FrameCryptor::new(&key, id);
        let open = FrameDecryptor::new(&key);
        let mut encoder = OpusEncoder::new()?;
        let mut decoder = OpusDecoder::new()?;
        let mut packet = [0; MAX_PACKET_SIZE + 64];
        let mut encoded = [0; MAX_PACKET_SIZE];
        let mut decoded = [0.0; FRAME_SIZE];
        let mut energy = 0.0;
        for frame in 0..12 {
            let pcm: [f32; FRAME_SIZE] = std::array::from_fn(|i| {
                let t = (frame * FRAME_SIZE + i) as f32 / 48_000.0;
                0.25 * (std::f32::consts::TAU * hz * t).sin()
            });
            let n = encoder.encode(&pcm, &mut encoded)?;
            let protected = seal.encrypt(&encoded[..n]);
            sender.send_to(&protected, receiver.local_addr()?)?;
            let (len, peer) = receiver.recv_from(&mut packet)?;
            assert_eq!(peer, sender.local_addr()?);
            let payload = open.decrypt(&packet[..len])?;
            assert_eq!(&payload[..], &encoded[..n]);
            assert_eq!(decoder.decode(&payload, &mut decoded)?, FRAME_SIZE);
            energy += decoded.iter().map(|s| s * s).sum::<f32>();
        }
        assert!(energy.is_finite() && energy > 1.0);
    }
    Ok(())
}
