//! LAN voice chat — full-duplex audio over UDP with RTP framing.
//!
//! Two instances talk to each other on a local network:
//!
//! ```text
//! Machine A: cargo run -p rip-transport --example lan_voice -- --local 5000 --remote 192.168.1.X:5001
//! Machine B: cargo run -p rip-transport --example lan_voice -- --local 5001 --remote 192.168.1.X:5000
//! ```
//!
//! For single-machine testing use two terminals with different ports:
//!
//! ```text
//! Terminal 1: cargo run -p rip-transport --example lan_voice -- --local 5000 --remote 127.0.0.1:5001
//! Terminal 2: cargo run -p rip-transport --example lan_voice -- --local 5001 --remote 127.0.0.1:5000
//! ```
//!
//! Set `RUST_LOG=debug` for stats or `RUST_LOG=trace` for per-packet detail.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use tokio::net::UdpSocket;

use rip_audio::capture::AudioCapture;
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::playback::AudioPlayback;
use rip_transport::jitter::JitterBuffer;
use rip_transport::rtp::RtpPacket;

#[derive(Parser)]
#[command(name = "lan-voice", about = "LAN voice chat over UDP/RTP")]
struct Args {
    /// Local UDP port to bind to.
    #[arg(long)]
    local: u16,

    /// Remote address to send audio to (e.g. 192.168.1.5:5001 or 127.0.0.1:5001).
    #[arg(long)]
    remote: String,

    /// Jitter buffer depth in frames (1 frame = 20 ms). Default: 3 (60 ms).
    #[arg(long, default_value = "3")]
    jitter: usize,
}

/// Playout interval: one Opus frame = 20 ms.
const PLAYOUT_INTERVAL: Duration = Duration::from_millis(20);
/// Stats logging interval.
const STATS_INTERVAL: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let local_addr = format!("0.0.0.0:{}", args.local);
    let remote_addr: std::net::SocketAddr = args.remote.parse()?;

    tracing::info!(
        local = %local_addr,
        remote = %remote_addr,
        jitter_frames = args.jitter,
        "Starting LAN voice"
    );

    // --- UDP socket ---
    let socket = Arc::new(UdpSocket::bind(&local_addr).await?);
    tracing::info!("Bound to {}", socket.local_addr()?);

    // --- Ring buffers ---
    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut capture_prod, mut capture_cons) = capture_rb.split();

    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut playback_prod, mut playback_cons) = playback_rb.split();

    // --- Jitter buffer ---
    let jitter = Arc::new(Mutex::new(JitterBuffer::new(args.jitter)));

    // --- Ctrl+C ---
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        r.store(false, Ordering::Relaxed);
    })?;

    // --- Audio I/O ---
    let _capture = AudioCapture::start(None, move |samples| {
        let pushed = capture_prod.push_slice(samples);
        if pushed < samples.len() {
            tracing::warn!(dropped = samples.len() - pushed, "Capture overflow");
        }
    })?;

    let _playback = AudioPlayback::start(None, move |buf| {
        let read = playback_cons.pop_slice(buf);
        for s in &mut buf[read..] {
            *s = 0.0;
        }
    })?;

    // --- Network recv task ---
    let recv_socket = socket.clone();
    let recv_jitter = jitter.clone();
    let recv_running = running.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 2000];
        loop {
            if !recv_running.load(Ordering::Relaxed) {
                break;
            }
            match recv_socket.recv_from(&mut buf).await {
                Ok((n, from)) => {
                    if let Some(pkt) = RtpPacket::deserialize(&buf[..n]) {
                        tracing::trace!(
                            seq = pkt.header.sequence,
                            bytes = pkt.payload.len(),
                            %from,
                            "Received RTP"
                        );
                        recv_jitter
                            .lock()
                            .unwrap()
                            .push(pkt.header.sequence, pkt.payload);
                    }
                }
                Err(e) => {
                    // Windows ICMP port unreachable when remote isn't listening yet.
                    if e.raw_os_error() == Some(10054) {
                        tracing::debug!("ICMP port unreachable (remote not ready)");
                        continue;
                    }
                    tracing::error!(%e, "UDP recv error");
                    break;
                }
            }
        }
    });

    // --- Main processing loop ---
    // Single 5 ms poll loop drives both send and playout. Playout is gated by
    // wall-clock time to ensure exactly one pop per 20 ms (matching Opus frame
    // rate) regardless of send activity.
    let ssrc: u32 = rand::random();
    let mut seq: u16 = 0;
    let mut timestamp: u32 = 0;
    let mut encoder = OpusEncoder::new()?;
    let mut decoder = OpusDecoder::new()?;

    let mut pcm_in = vec![0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];
    let mut pcm_out = vec![0f32; FRAME_SIZE];

    let mut frames_sent: u64 = 0;
    let mut frames_played: u64 = 0;

    println!("=== LAN Voice Active ===");
    println!("Local:  0.0.0.0:{}", args.local);
    println!("Remote: {}", remote_addr);
    println!("Press Ctrl+C to stop.\n");

    let mut tick = tokio::time::interval(Duration::from_millis(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut next_playout = Instant::now();
    let mut next_stats = Instant::now() + STATS_INTERVAL;

    loop {
        tick.tick().await;

        if !running.load(Ordering::Relaxed) {
            break;
        }

        // === SEND: encode captured audio and transmit ===
        while capture_cons.occupied_len() >= FRAME_SIZE {
            let read = capture_cons.pop_slice(&mut pcm_in);
            debug_assert_eq!(read, FRAME_SIZE);

            let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;
            let packet =
                RtpPacket::new_opus(seq, timestamp, ssrc, opus_buf[..encoded_len].to_vec());

            if let Err(e) = socket.send_to(&packet.serialize(), remote_addr).await {
                tracing::debug!(%e, "UDP send error");
            }

            tracing::trace!(seq, encoded_bytes = encoded_len, "Sent RTP");

            seq = seq.wrapping_add(1);
            timestamp = timestamp.wrapping_add(FRAME_SIZE as u32);
            frames_sent += 1;
        }

        // === PLAYOUT: pop one frame every 20 ms ===
        let now = Instant::now();
        while now >= next_playout {
            next_playout += PLAYOUT_INTERVAL;

            let payload = {
                let mut jb = jitter.lock().unwrap();
                if jb.is_buffering() {
                    // Not ready yet — reset playout deadline so we don't
                    // burst-pop once the buffer fills.
                    next_playout = now + PLAYOUT_INTERVAL;
                    None
                } else {
                    Some(jb.pop())
                }
            };

            match payload {
                Some(Some(data)) => match decoder.decode(&data, &mut pcm_out) {
                    Ok(samples) => {
                        let pushed = playback_prod.push_slice(&pcm_out[..samples]);
                        if pushed < samples {
                            tracing::warn!(dropped = samples - pushed, "Playback overflow");
                        }
                        frames_played += 1;
                    }
                    Err(e) => {
                        tracing::warn!(%e, "Opus decode error");
                        playback_prod.push_slice(&[0f32; FRAME_SIZE]);
                    }
                },
                Some(None) => {
                    // Packet loss — insert silence
                    playback_prod.push_slice(&[0f32; FRAME_SIZE]);
                    frames_played += 1;
                }
                None => {
                    // Still buffering
                }
            }
        }

        // === STATS ===
        if now >= next_stats {
            next_stats += STATS_INTERVAL;
            let (recv, late, lost, concealed) = jitter.lock().unwrap().stats();
            let jb_len = jitter.lock().unwrap().len();
            tracing::info!(
                sent = frames_sent,
                played = frames_played,
                jb_recv = recv,
                jb_late = late,
                jb_lost = lost,
                jb_concealed = concealed,
                jb_depth = jb_len,
                "Stats"
            );
        }
    }

    // Final stats
    let (recv, late, lost, concealed) = jitter.lock().unwrap().stats();
    println!("\n=== Session ended ===");
    println!(
        "Sent: {} frames ({:.1}s)  |  Played: {} frames ({:.1}s)",
        frames_sent,
        frames_sent as f64 * 0.02,
        frames_played,
        frames_played as f64 * 0.02,
    );
    println!(
        "Jitter buffer: {} received, {} late, {} lost, {} concealed",
        recv, late, lost, concealed
    );

    Ok(())
}
