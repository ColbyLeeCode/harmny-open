//! Audio loopback test: captures from mic -> Opus encode -> Opus decode -> plays to speakers.
//!
//! This verifies the entire audio pipeline works end-to-end on the local machine.
//!
//! Usage:
//!   cargo run -p rip-audio --example audio_loopback
//!
//! Set RUST_LOG for verbosity:
//!   RUST_LOG=debug  cargo run -p rip-audio --example audio_loopback
//!   RUST_LOG=trace  cargo run -p rip-audio --example audio_loopback

use anyhow::Result;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use rip_audio::capture::AudioCapture;
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::playback::AudioPlayback;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::info;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    info!("Starting audio loopback (48kHz mono, 20ms Opus frames)");

    // --- Ring buffers ---
    // Capture ring: mic callback -> processing thread
    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20); // ~400ms buffer
    let (mut capture_prod, mut capture_cons) = capture_rb.split();

    // Playback ring: processing thread -> speaker callback
    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut playback_prod, mut playback_cons) = playback_rb.split();

    // --- Start audio streams ---

    // Capture: push mic samples into ring buffer
    let _capture = AudioCapture::start(None, move |samples| {
        let pushed = capture_prod.push_slice(samples);
        if pushed < samples.len() {
            tracing::warn!(dropped = samples.len() - pushed, "Capture buffer overflow");
        }
    })?;

    // Playback: pull decoded samples from ring buffer
    let _playback = AudioPlayback::start(None, move |buf| {
        let read = playback_cons.pop_slice(buf);
        // Fill remaining with silence on underrun
        for sample in &mut buf[read..] {
            *sample = 0.0;
        }
    })?;

    // --- Ctrl+C handler ---
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        r.store(false, Ordering::Relaxed);
    })?;

    // --- Opus encoder/decoder ---
    let mut encoder = OpusEncoder::new()?;
    let mut decoder = OpusDecoder::new()?;

    let mut pcm_in = vec![0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];
    let mut pcm_out = vec![0f32; FRAME_SIZE];
    let mut frames_processed: u64 = 0;

    println!("=== Audio Loopback Active ===");
    println!("Speak into your microphone — you should hear yourself through speakers.");
    println!("Press Ctrl+C to stop.\n");

    // --- Processing loop ---
    while running.load(Ordering::Relaxed) {
        // Accumulate a full 20ms frame before encoding
        if capture_cons.occupied_len() >= FRAME_SIZE {
            // Read one frame from capture ring
            let read = capture_cons.pop_slice(&mut pcm_in);
            debug_assert_eq!(read, FRAME_SIZE);

            // Encode to Opus
            let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;

            // Decode back to PCM
            let decoded_samples = decoder.decode(&opus_buf[..encoded_len], &mut pcm_out)?;

            // Push decoded audio to playback ring
            let pushed = playback_prod.push_slice(&pcm_out[..decoded_samples]);
            if pushed < decoded_samples {
                tracing::warn!(
                    dropped = decoded_samples - pushed,
                    "Playback buffer overflow"
                );
            }

            frames_processed += 1;

            tracing::trace!(
                frame = frames_processed,
                encoded_bytes = encoded_len,
                decoded_samples,
                "Frame processed"
            );

            // Log stats every 5 seconds (250 frames * 20ms = 5s)
            if frames_processed % 250 == 0 {
                info!(
                    frames = frames_processed,
                    seconds = frames_processed as f64 * 0.02,
                    last_packet_bytes = encoded_len,
                    "Loopback running"
                );
            }
        } else {
            // Avoid busy-waiting — sleep ~1ms
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    info!(total_frames = frames_processed, "Shutting down");
    println!(
        "\nAudio loopback stopped. Processed {} frames ({:.1}s of audio).",
        frames_processed,
        frames_processed as f64 * 0.02
    );

    Ok(())
}
