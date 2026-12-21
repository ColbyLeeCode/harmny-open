//! WebRTC voice call with ICE/DTLS/SRTP via str0m.
//!
//! Supports NAT traversal via STUN (server-reflexive candidates) and
//! TURN (relay candidates) in addition to direct host candidates.
//!
//! # LAN / localhost (no STUN/TURN)
//!
//! ```text
//! # Terminal 1
//! cargo run -p rip-transport --example webrtc_voice -- --offer --signal-dir ./signal
//!
//! # Terminal 2
//! cargo run -p rip-transport --example webrtc_voice -- --answer --signal-dir ./signal
//! ```
//!
//! # With STUN (discover public IP)
//!
//! ```text
//! cargo run -p rip-transport --example webrtc_voice -- --offer \
//!     --stun-server stun.l.google.com:19302 --signal-dir ./signal
//! ```
//!
//! # With TURN (full relay fallback)
//!
//! ```text
//! cargo run -p rip-transport --example webrtc_voice -- --offer \
//!     --turn-server my-coturn.example.com:3478 \
//!     --turn-user alice --turn-pass secret \
//!     --signal-dir ./signal
//! ```

use std::io::{self, BufRead, Write as IoWrite};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::Engine;
use clap::Parser;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

use rip_audio::capture::AudioCapture;
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::playback::AudioPlayback;

use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::{Event, IceConnectionState, Input, Output, Rtc};

use rip_transport::nat::NatSocket;

// ─── CLI ────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "webrtc-voice",
    about = "WebRTC voice call via str0m with NAT traversal"
)]
struct Args {
    /// Run as offerer (creates the SDP offer).
    #[arg(long, conflicts_with = "answer")]
    offer: bool,

    /// Run as answerer (accepts an SDP offer).
    #[arg(long, conflicts_with = "offer")]
    answer: bool,

    /// Local UDP port to bind (0 = OS picks a free port).
    #[arg(long, default_value = "0")]
    port: u16,

    /// Override the local IP address used for ICE candidates.
    #[arg(long)]
    host: Option<String>,

    /// Directory for file-based SDP signaling.
    #[arg(long)]
    signal_dir: Option<PathBuf>,

    /// STUN server for discovering public (server-reflexive) address.
    /// Example: stun.l.google.com:19302
    #[arg(long)]
    stun_server: Option<String>,

    /// TURN server for relay allocation.
    /// Example: turn.example.com:3478
    #[arg(long)]
    turn_server: Option<String>,

    /// TURN username.
    #[arg(long)]
    turn_user: Option<String>,

    /// TURN password.
    #[arg(long)]
    turn_pass: Option<String>,
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

fn read_line_from_stdin(prompt: &str) -> Result<String> {
    print!("{}", prompt);
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// Resolve a host:port string to a SocketAddr, preferring IPv4.
async fn resolve_addr(s: &str) -> Result<SocketAddr> {
    use tokio::net::lookup_host;
    let addrs: Vec<SocketAddr> = lookup_host(s)
        .await
        .context(format!("Failed to resolve {}", s))?
        .collect();
    // Prefer IPv4 since our socket binds to 0.0.0.0.
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .context(format!("No addresses for {}", s))
}

// ─── Main ───────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    if !args.offer && !args.answer {
        bail!("Specify either --offer or --answer");
    }

    // ── Create NatSocket ────────────────────────────────────────────────
    let host_override = match &args.host {
        Some(h) => Some(h.parse().context("Invalid --host IP")?),
        None => None,
    };
    let mut nat = NatSocket::bind(args.port, host_override).await?;

    // ── STUN gathering ──────────────────────────────────────────────────
    if let Some(ref stun_str) = args.stun_server {
        let stun_addr = resolve_addr(stun_str).await?;
        match nat.gather_srflx(stun_addr).await {
            Ok(addr) => println!("STUN: discovered public address {}", addr),
            Err(e) => tracing::warn!(%e, "STUN gathering failed (continuing without srflx)"),
        }
    }

    // ── TURN allocation ─────────────────────────────────────────────────
    if let Some(ref turn_str) = args.turn_server {
        let turn_addr = resolve_addr(turn_str).await?;
        let user = args
            .turn_user
            .as_deref()
            .context("--turn-user required when using --turn-server")?;
        let pass = args
            .turn_pass
            .as_deref()
            .context("--turn-pass required when using --turn-server")?;
        match nat.allocate_turn(turn_addr, user, pass).await {
            Ok(relay) => println!("TURN: relay address {}", relay),
            Err(e) => tracing::warn!(%e, "TURN allocation failed (continuing without relay)"),
        }
    }

    // ── Create Rtc instance and add all candidates ──────────────────────
    let mut rtc = Rtc::new(Instant::now());

    let candidates = nat.candidates();
    for c in &candidates {
        tracing::info!(candidate = %c, "Adding local ICE candidate");
        rtc.add_local_candidate(c.clone());
    }

    if candidates.is_empty() {
        bail!("No ICE candidates available");
    }

    // ── SDP negotiation ─────────────────────────────────────────────────
    let mut audio_mid: Option<Mid> = None;
    let use_files = args.signal_dir.is_some();

    if let Some(ref dir) = args.signal_dir {
        std::fs::create_dir_all(dir).context("Failed to create signal directory")?;
    }

    if args.offer {
        println!("\n=== WebRTC Voice (Offerer) ===\n");

        let mut api = rtc.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        audio_mid = Some(mid);

        let (offer, pending) = api.apply().context("Failed to create SDP offer")?;

        let json = serde_json::to_vec(&offer)?;
        let encoded = b64().encode(&json);

        let answer_b64 = if use_files {
            let dir = args.signal_dir.as_ref().unwrap();
            let offer_path = dir.join("offer.b64");
            let answer_path = dir.join("answer.b64");
            let _ = std::fs::remove_file(&answer_path);
            std::fs::write(&offer_path, &encoded)?;
            println!("Offer written to {}", offer_path.display());
            println!("Waiting for answer file...");
            loop {
                if answer_path.exists() {
                    let content = std::fs::read_to_string(&answer_path)?;
                    let trimmed = content.trim().to_string();
                    if !trimmed.is_empty() {
                        break trimmed;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        } else {
            println!("Copy this OFFER and paste it into the answerer:\n");
            println!("{}\n", encoded);
            read_line_from_stdin("Paste the ANSWER from the answerer:\n> ")?
        };

        let answer_json = b64().decode(&answer_b64).context("Invalid base64")?;
        let answer = serde_json::from_slice(&answer_json).context("Invalid SDP answer JSON")?;

        rtc.sdp_api()
            .accept_answer(pending, answer)
            .context("Failed to accept SDP answer")?;

        println!("Answer accepted. Connecting...\n");
    } else {
        println!("\n=== WebRTC Voice (Answerer) ===\n");

        let offer_b64 = if use_files {
            let dir = args.signal_dir.as_ref().unwrap();
            let offer_path = dir.join("offer.b64");
            println!("Waiting for offer file at {}...", offer_path.display());
            loop {
                if offer_path.exists() {
                    let content = std::fs::read_to_string(&offer_path)?;
                    let trimmed = content.trim().to_string();
                    if !trimmed.is_empty() {
                        break trimmed;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        } else {
            read_line_from_stdin("Paste the OFFER from the offerer:\n> ")?
        };

        let offer_json = b64().decode(&offer_b64).context("Invalid base64")?;
        let offer = serde_json::from_slice(&offer_json).context("Invalid SDP offer JSON")?;

        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .context("Failed to accept SDP offer")?;

        let json = serde_json::to_vec(&answer)?;
        let encoded = b64().encode(&json);

        if use_files {
            let dir = args.signal_dir.as_ref().unwrap();
            let answer_path = dir.join("answer.b64");
            std::fs::write(&answer_path, &encoded)?;
            println!("Answer written to {}", answer_path.display());
        } else {
            println!("\nCopy this ANSWER and paste it into the offerer:\n");
            println!("{}\n", encoded);
        }

        println!("Connecting...\n");
    }

    // ── Audio I/O ───────────────────────────────────────────────────────
    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut capture_prod, mut capture_cons) = capture_rb.split();

    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut playback_prod, mut playback_cons) = playback_rb.split();

    let _capture = AudioCapture::start(None, move |samples| {
        capture_prod.push_slice(samples);
    })?;

    let _playback = AudioPlayback::start(None, move |buf| {
        let read = playback_cons.pop_slice(buf);
        for s in &mut buf[read..] {
            *s = 0.0;
        }
    })?;

    // ── Ctrl+C ──────────────────────────────────────────────────────────
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        r.store(false, Ordering::Relaxed);
    })?;

    // ── Codec ───────────────────────────────────────────────────────────
    let mut encoder = OpusEncoder::new()?;
    let mut decoder = OpusDecoder::new()?;
    let mut pcm_in = vec![0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];
    let mut pcm_out = vec![0f32; FRAME_SIZE];

    let mut out_media_numer: u64 = 0;
    let mut frames_sent: u64 = 0;
    let mut frames_recv: u64 = 0;
    let mut connected = false;
    let mut next_stats = Instant::now() + Duration::from_secs(5);

    // ── Run loop ────────────────────────────────────────────────────────
    let mut buf = vec![0u8; 2000];

    println!("=== Waiting for ICE + DTLS... ===\n");

    loop {
        if !running.load(Ordering::Relaxed) || !rtc.is_alive() {
            break;
        }

        // ── Write captured audio into str0m ─────────────────────────
        if connected {
            if let Some(mid) = audio_mid {
                while capture_cons.occupied_len() >= FRAME_SIZE {
                    let read = capture_cons.pop_slice(&mut pcm_in);
                    debug_assert_eq!(read, FRAME_SIZE);

                    let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;

                    if let Some(writer) = rtc.writer(mid) {
                        let pt_and_rate = {
                            writer
                                .payload_params()
                                .next()
                                .map(|p| (p.pt(), p.spec().clock_rate))
                        };
                        if let Some((pt, clock_rate)) = pt_and_rate {
                            let media_time = MediaTime::new(out_media_numer, clock_rate);
                            let now = Instant::now();
                            writer
                                .write(pt, now, media_time, &opus_buf[..encoded_len])
                                .ok();
                            out_media_numer += FRAME_SIZE as u64;
                            frames_sent += 1;
                        }
                    }
                }
            }
        } else {
            // Drain capture buffer while not connected.
            while capture_cons.occupied_len() >= FRAME_SIZE {
                capture_cons.pop_slice(&mut pcm_in);
            }
        }

        // ── Drain all str0m outputs ─────────────────────────────────
        let timeout = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,

                Ok(Output::Transmit(t)) => {
                    // Route via NatSocket (handles TURN relay if needed).
                    if let Err(e) = nat.send(t.source, t.destination, &t.contents).await {
                        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
                            if io_err.raw_os_error() != Some(10054) {
                                tracing::debug!(%e, "send error");
                            }
                        }
                    }
                }

                Ok(Output::Event(event)) => match event {
                    Event::IceConnectionStateChange(state) => {
                        tracing::info!(?state, "ICE state changed");
                        match state {
                            IceConnectionState::Connected | IceConnectionState::Completed => {
                                if !connected {
                                    connected = true;
                                    println!("=== ICE + DTLS connected! ===");
                                }
                            }
                            IceConnectionState::Disconnected => {
                                println!("\n=== Disconnected ===");
                                break Instant::now();
                            }
                            _ => {}
                        }
                    }

                    Event::MediaAdded(media) => {
                        tracing::info!(mid = ?media.mid, kind = ?media.kind, "Media added");
                        if media.kind == MediaKind::Audio {
                            audio_mid = Some(media.mid);
                            if connected {
                                println!("=== Audio is flowing. Press Ctrl+C to stop. ===\n");
                            }
                        }
                    }

                    Event::MediaData(data) => match decoder.decode(&data.data, &mut pcm_out) {
                        Ok(samples) => {
                            playback_prod.push_slice(&pcm_out[..samples]);
                            frames_recv += 1;
                        }
                        Err(e) => {
                            tracing::warn!(%e, "Opus decode error");
                        }
                    },

                    _ => {
                        tracing::trace!(?event, "Unhandled event");
                    }
                },

                Err(e) => {
                    tracing::error!(%e, "Rtc error");
                    break Instant::now();
                }
            }
        };

        if !rtc.is_alive() {
            break;
        }

        // ── Stats ───────────────────────────────────────────────────
        let now = Instant::now();
        if now >= next_stats {
            next_stats = now + Duration::from_secs(5);
            tracing::info!(sent = frames_sent, recv = frames_recv, connected, "Stats");
        }

        // ── Wait for network input or timeout ───────────────────────
        let duration = if timeout > now {
            timeout.duration_since(now).min(Duration::from_millis(5))
        } else {
            Duration::ZERO
        };

        buf.resize(2000, 0);

        tokio::select! {
            result = nat.recv(&mut buf) => {
                match result {
                    Ok((n, source, is_relayed)) => {
                        let input = nat.make_receive(&buf[..n], source, is_relayed);
                        if let Err(e) = rtc.handle_input(input) {
                            tracing::debug!(%e, "handle_input error");
                        }
                    }
                    Err(e) => {
                        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
                            if io_err.raw_os_error() != Some(10054) {
                                tracing::debug!(%e, "recv error");
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep(duration) => {
                rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
        }
    }

    println!(
        "\nSession ended. Sent {} frames ({:.1}s), received {} frames ({:.1}s).",
        frames_sent,
        frames_sent as f64 * 0.02,
        frames_recv,
        frames_recv as f64 * 0.02,
    );

    Ok(())
}
