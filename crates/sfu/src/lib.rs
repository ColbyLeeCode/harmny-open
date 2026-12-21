//! SFU (Selective Forwarding Unit) for multi-party voice.
//!
//! The SFU receives audio from each connected participant and forwards
//! it to all other participants. It does not decode or mix audio — it
//! forwards raw Opus payloads, re-encrypted with each destination's SRTP.
//!
//! ## Architecture
//!
//! - One [`str0m::Rtc`] instance per participant, all sharing a single UDP socket
//! - TCP signaling server for SDP exchange (newline-delimited JSON)
//! - Pre-allocated send tracks per participant (no mid-session renegotiation)
//! - Media forwarding: when `Event::MediaData` arrives from participant A,
//!   the payload is written to all other participants' assigned send tracks

pub mod participant;
pub mod signaling;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;

use str0m::change::SdpPendingOffer;
use str0m::media::{Direction, MediaKind, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output};

use participant::{top_k_speakers, Participant, MAX_SEND_SLOTS, TOP_K_SPEAKERS};
use signaling::SignalMessage;

use rip_transport::webrtc::detect_local_ip;

// ─── SFU Server ─────────────────────────────────────────────────────────────

/// Configuration for the SFU server.
pub struct SfuConfig {
    /// UDP port for WebRTC media.
    pub media_port: u16,
    /// TCP port for signaling (0 = OS-assigned).
    pub signal_port: u16,
    /// Override local IP (auto-detected if None).
    pub host_ip: Option<std::net::IpAddr>,
    /// Optional STUN server for discovering the public (srflx) address.
    pub stun_server: Option<String>,
    /// Optional TURN relay server (e.g. "turn.example.com:3478").
    /// Enables media relay so the SFU works behind NAT without port forwarding.
    pub turn_server: Option<String>,
    /// TURN username (required if turn_server is set).
    pub turn_username: Option<String>,
    /// TURN password (required if turn_server is set).
    pub turn_password: Option<String>,
    /// If set, the actual bound TCP signal port is sent here once the listener
    /// is ready.  Callers await this to know the SFU started without error.
    pub ready_tx: Option<tokio::sync::oneshot::Sender<u16>>,
}

/// Commands from per-connection signaling tasks to the main SFU loop.
pub enum SfuCommand {
    /// A new client connected and sent a Join message.
    NewParticipant {
        conn_id: u32,
        name: String,
        /// Channel to send signaling messages back to this client.
        tx: mpsc::UnboundedSender<SignalMessage>,
    },
    /// Client sent an SDP answer.
    SdpAnswer { conn_id: u32, sdp: String },
    /// Client disconnected.
    Disconnected { conn_id: u32 },
    /// Relay a signaling message from one client to all others (broadcast).
    /// Used for E2EE key exchange messages.
    Relay { from_id: u32, msg: SignalMessage },
    /// Client reported speaking level (Phase 10 VAD).
    Speaking { conn_id: u32, level: f32 },
}

/// Run the SFU server.
///
/// This is the main entry point. It blocks until shutdown.
pub async fn run_sfu(
    config: SfuConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let local_ip = config
        .host_ip
        .unwrap_or_else(|| detect_local_ip().expect("Failed to detect local IP"));

    // Bind UDP socket for media.
    let udp_bind: SocketAddr = format!("0.0.0.0:{}", config.media_port).parse().unwrap();
    let udp_socket = UdpSocket::bind(udp_bind)
        .await
        .context("Failed to bind UDP socket")?;
    let udp_local = udp_socket.local_addr()?;
    let candidate_addr: SocketAddr = (local_ip, udp_local.port()).into();

    // Discover public (server-reflexive) address via STUN if configured.
    let srflx_addr: Option<SocketAddr> = if let Some(ref stun_str) = config.stun_server {
        match resolve_host(stun_str).await {
            Ok(stun_addr) => {
                match rip_transport::stun::gather_srflx(&udp_socket, stun_addr).await {
                    Ok(addr) => {
                        tracing::info!(%addr, "STUN: discovered public address");
                        Some(addr)
                    }
                    Err(e) => {
                        tracing::warn!(%e, "STUN gathering failed, continuing with host candidate only");
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!(%e, stun_server = %stun_str, "Failed to resolve STUN server");
                None
            }
        }
    } else {
        None
    };

    // Allocate a TURN relay so the SFU is reachable without port forwarding.
    let mut turn_client: Option<rip_transport::turn::TurnClient> = None;
    let relay_addr: Option<SocketAddr> = if let Some(ref turn_str) = config.turn_server {
        let user = config.turn_username.as_deref().unwrap_or("");
        let pass = config.turn_password.as_deref().unwrap_or("");
        match resolve_host(turn_str).await {
            Ok(turn_addr) => {
                let mut client = rip_transport::turn::TurnClient::new(turn_addr, user, pass);
                match client.allocate(&udp_socket).await {
                    Ok(relay) => {
                        tracing::info!(%relay, "TURN: relay allocated");
                        turn_client = Some(client);
                        Some(relay)
                    }
                    Err(e) => {
                        tracing::warn!(%e, "TURN allocation failed, continuing without relay");
                        None
                    }
                }
            }
            Err(e) => {
                tracing::warn!(%e, turn_server = %turn_str, "Failed to resolve TURN server");
                None
            }
        }
    } else {
        None
    };
    // Track peers that have TURN permissions (keyed by IP, per RFC 8656).
    let mut turn_permitted: std::collections::HashSet<std::net::IpAddr> =
        std::collections::HashSet::new();

    tracing::info!(%udp_local, %candidate_addr, ?srflx_addr, ?relay_addr, "SFU media socket ready");

    // Bind TCP socket for signaling.
    let tcp_bind: SocketAddr = format!("0.0.0.0:{}", config.signal_port).parse().unwrap();
    let tcp_listener = TcpListener::bind(tcp_bind)
        .await
        .context("Failed to bind TCP signaling socket")?;
    let tcp_local = tcp_listener.local_addr()?;

    // Notify caller that the SFU bound successfully and report the actual port.
    if let Some(tx) = config.ready_tx {
        let _ = tx.send(tcp_local.port());
    }

    tracing::info!(%tcp_local, "SFU signaling socket ready");
    if let Some(relay) = relay_addr {
        println!(
            "SFU running — signal: {}, media: {} (host: {}, relay: {})",
            tcp_local, udp_local, candidate_addr, relay
        );
    } else if let Some(srflx) = srflx_addr {
        println!(
            "SFU running — signal: {}, media: {} (host: {}, public: {})",
            tcp_local, udp_local, candidate_addr, srflx
        );
    } else {
        println!(
            "SFU running — signal: {}, media: {} (candidate: {})",
            tcp_local, udp_local, candidate_addr
        );
    }

    // Channel for commands from signaling tasks.
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SfuCommand>();

    // Participant state.
    let mut participants: HashMap<u32, Participant> = HashMap::new();
    // Signaling channels for sending messages to each participant's TCP task.
    let mut signal_txs: HashMap<u32, mpsc::UnboundedSender<SignalMessage>> = HashMap::new();
    // Pending SDP offers awaiting answers.
    let mut pending_offers: HashMap<u32, SdpPendingOffer> = HashMap::new();
    let mut next_id: u32 = 1;

    let mut udp_buf = vec![0u8; 2000];
    let mut turn_buf = vec![0u8; 2000]; // scratch buffer for TURN-unwrapped payloads

    let b64 = base64::engine::general_purpose::STANDARD;

    // Periodic TURN allocation refresh (every 4 minutes, allocation lasts 10 min).
    let mut turn_refresh = tokio::time::interval(Duration::from_secs(240));
    turn_refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // ── Top-K speaker tracking (Phase 10) ─────────────────────────
    /// How long a speaker stays "active" after last Speaking report.
    const SPEAKER_HOLD: Duration = Duration::from_millis(600);
    /// How often to recompute active speaker sets and notify clients.
    const SPEAKER_TICK: Duration = Duration::from_millis(100);
    let mut last_speaker_tick = Instant::now();
    // Previous active speaker set per listener (to detect changes).
    let mut prev_active: HashMap<u32, Vec<u32>> = HashMap::new();

    loop {
        if *shutdown.borrow() {
            break;
        }

        // Calculate the earliest timeout across all participants.
        let now = Instant::now();
        let min_timeout = participants
            .values()
            .map(|p| p.next_timeout)
            .min()
            .unwrap_or(now + Duration::from_millis(5));
        let sleep_dur = if min_timeout > now {
            min_timeout
                .duration_since(now)
                .min(Duration::from_millis(5))
        } else {
            Duration::ZERO
        };

        tokio::select! {
            // ── Accept new TCP connections ───────────────────────────
            result = tcp_listener.accept() => {
                if let Ok((stream, addr)) = result {
                    let conn_id = next_id;
                    next_id += 1;
                    let cmd_tx = cmd_tx.clone();

                    tracing::info!(%addr, conn_id, "New signaling connection");

                    // Spawn a task for this connection.
                    tokio::spawn(async move {
                        if let Err(e) = handle_signaling_connection(stream, conn_id, cmd_tx).await {
                            tracing::debug!(conn_id, %e, "Signaling connection ended");
                        }
                    });
                }
            }

            // ── Receive commands from signaling tasks ────────────────
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    SfuCommand::NewParticipant { conn_id, name, tx } => {
                        tracing::info!(conn_id, %name, "Participant joining");

                        // Create participant with fresh Rtc.
                        let mut p = Participant::new(conn_id, name.clone());

                        // Add ICE candidates (host + optional srflx + optional relay).
                        let cand = Candidate::host(candidate_addr, "udp")
                            .expect("valid candidate");
                        p.rtc.add_local_candidate(cand);
                        if let Some(srflx) = srflx_addr {
                            if let Ok(c) = Candidate::server_reflexive(srflx, candidate_addr, "udp") {
                                p.rtc.add_local_candidate(c);
                            }
                        }
                        if let Some(relay) = relay_addr {
                            if let Ok(c) = Candidate::relayed(relay, candidate_addr, "udp") {
                                p.rtc.add_local_candidate(c);
                            }
                        }

                        // Create SDP offer with pre-allocated tracks.
                        // We capture Mids directly here (offerer doesn't get MediaAdded events).
                        let mut api = p.rtc.sdp_api();

                        // 1 RecvOnly track (client sends audio to SFU).
                        let recv_mid = api.add_media(
                            MediaKind::Audio,
                            Direction::RecvOnly,
                            None, None, None,
                        );
                        p.recv_mid = Some(recv_mid);

                        // MAX_SEND_SLOTS SendOnly tracks (SFU sends forwarded audio to client).
                        for _ in 0..MAX_SEND_SLOTS {
                            let send_mid = api.add_media(
                                MediaKind::Audio,
                                Direction::SendOnly,
                                None, None, None,
                            );
                            p.send_mids.push(send_mid);
                        }

                        let (offer, pending_offer) = api.apply()
                            .expect("Failed to create SDP offer");

                        // Send Welcome + Offer to client.
                        let _ = tx.send(SignalMessage::Welcome { id: conn_id });

                        let offer_json = serde_json::to_vec(&offer).unwrap();
                        let offer_b64 = b64.encode(&offer_json);
                        let _ = tx.send(SignalMessage::Offer { sdp: offer_b64 });

                        // Notify existing participants about the new one.
                        for (&pid, ptx) in &signal_txs {
                            let _ = ptx.send(SignalMessage::ParticipantJoined {
                                id: conn_id,
                                name: name.clone(),
                            });

                            // Assign a send slot on the existing participant for the new one.
                            if let Some(existing) = participants.get_mut(&pid) {
                                existing.assign_slot(conn_id);
                            }
                        }

                        // Assign send slots on the new participant for all existing ones.
                        let existing_ids: Vec<(u32, String)> = participants
                            .values()
                            .map(|ep| (ep.id, ep.name.clone()))
                            .collect();
                        for (eid, ename) in &existing_ids {
                            p.assign_slot(*eid);
                            // Tell the new client about existing participants.
                            let _ = tx.send(SignalMessage::ParticipantJoined {
                                id: *eid,
                                name: ename.clone(),
                            });
                        }

                        // Give the Rtc an initial timeout so poll_output() works.
                        let _ = p.rtc.handle_input(Input::Timeout(Instant::now()));

                        // Store state.
                        pending_offers.insert(conn_id, pending_offer);
                        signal_txs.insert(conn_id, tx);
                        participants.insert(conn_id, p);
                    }

                    SfuCommand::SdpAnswer { conn_id, sdp } => {
                        if let Some(pending) = pending_offers.remove(&conn_id) {
                            let answer_json = b64.decode(&sdp)
                                .context("Invalid base64 in SDP answer");
                            match answer_json {
                                Ok(json) => {
                                    let answer = serde_json::from_slice(&json);
                                    match answer {
                                        Ok(answer) => {
                                            if let Some(p) = participants.get_mut(&conn_id) {
                                                if let Err(e) = p.rtc.sdp_api().accept_answer(pending, answer) {
                                                    tracing::error!(conn_id, %e, "Failed to accept SDP answer");
                                                } else {
                                                    tracing::info!(conn_id, "SDP answer accepted");
                                                    p.sdp_complete = true;
                                                    // str0m needs a Timeout after state changes.
                                                    let _ = p.rtc.handle_input(Input::Timeout(Instant::now()));
                                                }
                                            }
                                        }
                                        Err(e) => tracing::error!(conn_id, %e, "Invalid SDP answer JSON"),
                                    }
                                }
                                Err(e) => tracing::error!(conn_id, %e, "Invalid SDP answer encoding"),
                            }
                        }
                    }

                    SfuCommand::Disconnected { conn_id } => {
                        tracing::info!(conn_id, "Participant disconnected");
                        participants.remove(&conn_id);
                        signal_txs.remove(&conn_id);
                        pending_offers.remove(&conn_id);

                        // Notify remaining participants.
                        for ptx in signal_txs.values() {
                            let _ = ptx.send(SignalMessage::ParticipantLeft { id: conn_id });
                        }
                    }

                    SfuCommand::Relay { from_id, msg } => {
                        // Broadcast key exchange message to all OTHER participants.
                        for (&pid, ptx) in &signal_txs {
                            if pid != from_id {
                                let _ = ptx.send(msg.clone());
                            }
                        }
                    }

                    SfuCommand::Speaking { conn_id, level } => {
                        if let Some(p) = participants.get_mut(&conn_id) {
                            p.update_speaking(level);
                        }
                    }
                }
            }

            // ── Receive UDP data ─────────────────────────────────────
            result = udp_socket.recv_from(&mut udp_buf) => {
                match result {
                    Ok((n, source)) => {
                        let now = Instant::now();
                        // Check for TURN relay data and unwrap if needed.
                        let (pkt_data, real_source, dest) =
                            if let Some(ref turn) = turn_client {
                                if turn.is_turn_data(source, &udp_buf[..n]) {
                                    if let Some((peer, payload)) = turn.unwrap_recv_owned(&udp_buf[..n]) {
                                        let len = payload.len().min(turn_buf.len());
                                        turn_buf[..len].copy_from_slice(&payload[..len]);
                                        (len, peer, relay_addr.unwrap_or(candidate_addr))
                                    } else {
                                        continue; // Unrecognized TURN data
                                    }
                                } else {
                                    (n, source, candidate_addr)
                                }
                            } else {
                                (n, source, candidate_addr)
                            };
                        let buf_ref = if dest != candidate_addr { &turn_buf } else { &udp_buf };
                        let receive = Receive {
                            proto: Protocol::Udp,
                            source: real_source,
                            destination: dest,
                            contents: (&buf_ref[..pkt_data]).try_into().unwrap(),
                        };
                        let input = Input::Receive(now, receive);

                        // Route to the correct Rtc (only SDP-complete participants).
                        for p in participants.values_mut() {
                            if !p.sdp_complete {
                                continue;
                            }
                            if p.rtc.accepts(&input) {
                                let _ = p.rtc.handle_input(Input::Timeout(now));
                                if let Err(e) = p.rtc.handle_input(input) {
                                    tracing::debug!(id = p.id, %e, "handle_input error");
                                }
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        if e.raw_os_error() != Some(10054) {
                            tracing::debug!(%e, "UDP recv error");
                        }
                    }
                }
            }

            // ── TURN refresh ─────────────────────────────────────────
            _ = turn_refresh.tick(), if turn_client.is_some() => {
                if let Some(ref mut turn) = turn_client {
                    if let Err(e) = turn.refresh(&udp_socket).await {
                        tracing::warn!(%e, "TURN refresh failed");
                    }
                }
            }

            // ── Timeout ──────────────────────────────────────────────
            _ = tokio::time::sleep(sleep_dur) => {}
        }

        // Drain any remaining queued UDP packets so that a burst of
        // packets from multiple participants is fully ingested before
        // the Rtc poll / forward pass.
        loop {
            match udp_socket.try_recv_from(&mut udp_buf) {
                Ok((n, source)) => {
                    let now = Instant::now();
                    // TURN unwrap (same logic as the async recv above).
                    let (pkt_data, real_source, dest) = if let Some(ref turn) = turn_client {
                        if turn.is_turn_data(source, &udp_buf[..n]) {
                            if let Some((peer, payload)) = turn.unwrap_recv_owned(&udp_buf[..n]) {
                                let len = payload.len().min(turn_buf.len());
                                turn_buf[..len].copy_from_slice(&payload[..len]);
                                (len, peer, relay_addr.unwrap_or(candidate_addr))
                            } else {
                                continue;
                            }
                        } else {
                            (n, source, candidate_addr)
                        }
                    } else {
                        (n, source, candidate_addr)
                    };
                    let buf_ref = if dest != candidate_addr {
                        &turn_buf
                    } else {
                        &udp_buf
                    };
                    let receive = Receive {
                        proto: Protocol::Udp,
                        source: real_source,
                        destination: dest,
                        contents: (&buf_ref[..pkt_data]).try_into().unwrap(),
                    };
                    let input = Input::Receive(now, receive);
                    for p in participants.values_mut() {
                        if !p.sdp_complete {
                            continue;
                        }
                        if p.rtc.accepts(&input) {
                            let _ = p.rtc.handle_input(Input::Timeout(now));
                            if let Err(e) = p.rtc.handle_input(input) {
                                tracing::debug!(id = p.id, %e, "handle_input error");
                            }
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }

        // ── Process all Rtc instances ────────────────────────────────
        // Collect outputs first, then forward.
        let pids: Vec<u32> = participants.keys().copied().collect();

        // Step 1: Provide timeout to all Rtcs, then poll for events/transmits.
        let mut transmits: Vec<(SocketAddr, SocketAddr, Vec<u8>)> = Vec::new();
        let mut forwards: Vec<(u32, Vec<u8>)> = Vec::new();
        let now = Instant::now();

        for &pid in &pids {
            let p = participants.get_mut(&pid).unwrap();
            // Skip participants whose SDP hasn't been completed (DTLS not inited).
            if !p.sdp_complete {
                continue;
            }
            // str0m requires a Timeout input before poll_output.
            let _ = p.rtc.handle_input(Input::Timeout(now));
            loop {
                match p.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        p.next_timeout = t;
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        transmits.push((t.source, t.destination, t.contents.to_vec()));
                    }
                    Ok(Output::Event(event)) => {
                        match event {
                            Event::IceConnectionStateChange(state) => {
                                tracing::info!(id = p.id, ?state, "ICE state");
                                match state {
                                    IceConnectionState::Connected
                                    | IceConnectionState::Completed => {
                                        if !p.connected {
                                            p.connected = true;
                                            println!(
                                                "  Participant {} ({}) connected",
                                                p.id, p.name
                                            );
                                        }
                                    }
                                    IceConnectionState::Disconnected => {
                                        p.connected = false;
                                        println!(
                                            "  Participant {} ({}) disconnected",
                                            p.id, p.name
                                        );
                                    }
                                    _ => {}
                                }
                            }
                            Event::MediaAdded(media) => {
                                tracing::info!(
                                    id = p.id,
                                    mid = ?media.mid,
                                    kind = ?media.kind,
                                    dir = ?media.direction,
                                    "Media added"
                                );
                                // Note: The SFU is the offerer, so MediaAdded events
                                // may not fire for all tracks. Mids are captured
                                // directly from add_media() during offer creation.
                            }
                            Event::MediaData(data) => {
                                // Forward this audio to all other participants.
                                forwards.push((p.id, data.data.to_vec()));
                            }
                            _ => {}
                        }
                    }
                    Err(e) => {
                        tracing::debug!(id = p.id, %e, "Rtc error");
                        break;
                    }
                }
            }
        }

        // Step 2: Send all UDP transmits, routing through TURN if needed.
        for (source, dest, contents) in &transmits {
            // If source matches the relay address, route through TURN.
            if let (Some(relay), Some(ref mut turn)) = (relay_addr, &mut turn_client) {
                if *source == relay {
                    // Lazily create TURN permission + channel binding for new peers.
                    if !turn_permitted.contains(&dest.ip()) {
                        if let Err(e) = turn.create_permission(&udp_socket, *dest).await {
                            tracing::warn!(%e, %dest, "TURN permission creation failed");
                        } else {
                            let _ = turn.channel_bind(&udp_socket, *dest).await;
                            turn_permitted.insert(dest.ip());
                            tracing::debug!(%dest, "TURN permission created for peer");
                        }
                    }
                    let wrapped = turn.wrap_send(*dest, contents);
                    if let Err(e) = udp_socket.send_to(&wrapped, turn.server_addr()).await {
                        if e.raw_os_error() != Some(10054) {
                            tracing::debug!(%e, "TURN send error");
                        }
                    }
                    continue;
                }
            }
            // Direct send (host or srflx path).
            if let Err(e) = udp_socket.send_to(contents, dest).await {
                if e.raw_os_error() != Some(10054) {
                    tracing::debug!(%e, "UDP send error");
                }
            }
        }

        // Step 3: Decay speaking state and compute top-K.
        let now = Instant::now();
        for p in participants.values_mut() {
            p.decay_speaking(SPEAKER_HOLD);
        }

        // Step 4: Forward audio — only from top-K active speakers per listener.
        // If fewer than TOP_K participants are speaking, forward all audio
        // (small-group optimization: don't drop audio when <=K people are in the call).
        let total_connected: usize = participants.values().filter(|p| p.connected).count();
        let use_topk = total_connected > TOP_K_SPEAKERS + 1;

        // Pre-collect active speaker flags to avoid borrow conflicts.
        let active_flags: HashMap<u32, bool> = participants
            .iter()
            .map(|(&id, p)| (id, p.is_active_speaker))
            .collect();

        for (source_id, payload) in &forwards {
            // Top-K gate: skip non-active sources when we have many participants.
            if use_topk {
                let is_active = active_flags.get(source_id).copied().unwrap_or(false);
                if !is_active {
                    continue;
                }
            }

            for (&dest_id, dest) in participants.iter_mut() {
                if dest_id == *source_id {
                    continue;
                }
                if !dest.connected {
                    continue;
                }

                if let Some(mid) = dest.send_mid_for(*source_id) {
                    if let Some(writer) = dest.rtc.writer(mid) {
                        let pt_and_rate = {
                            writer
                                .payload_params()
                                .next()
                                .map(|pp| (pp.pt(), pp.spec().clock_rate))
                        };
                        if let Some((pt, clock_rate)) = pt_and_rate {
                            let slot = dest.slot_map.get(source_id).copied().unwrap_or(0);
                            let counter = &mut dest.media_counters[slot];
                            let media_time = MediaTime::new(*counter, clock_rate);
                            writer
                                .write(pt, Instant::now(), media_time, payload.clone())
                                .ok();
                            *counter += 960; // 20ms at 48kHz
                        }
                    }
                }
            }
        }

        // Step 5: Periodically recompute active speaker sets and notify clients.
        if now.duration_since(last_speaker_tick) >= SPEAKER_TICK {
            last_speaker_tick = now;
            let listener_ids: Vec<u32> = participants.keys().copied().collect();
            for &lid in &listener_ids {
                let speakers = top_k_speakers(&participants, lid, TOP_K_SPEAKERS);
                let prev = prev_active.entry(lid).or_default();
                if *prev != speakers {
                    *prev = speakers.clone();
                    if let Some(tx) = signal_txs.get(&lid) {
                        let _ = tx.send(SignalMessage::ActiveSpeakers { speakers });
                    }
                }
            }
        }
    }

    println!("SFU shutting down.");
    Ok(())
}

// ─── Signaling connection handler ───────────────────────────────────────────

async fn handle_signaling_connection(
    stream: tokio::net::TcpStream,
    conn_id: u32,
    cmd_tx: mpsc::UnboundedSender<SfuCommand>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);

    // Create a channel for SFU → client messages.
    let (to_client_tx, mut to_client_rx) = mpsc::unbounded_channel::<SignalMessage>();

    // Read the first message (should be Join).
    let first_msg = signaling::read_message(&mut reader).await?;
    match first_msg {
        SignalMessage::Join { name } => {
            cmd_tx.send(SfuCommand::NewParticipant {
                conn_id,
                name,
                tx: to_client_tx,
            })?;
        }
        _ => anyhow::bail!("Expected Join message, got {:?}", first_msg),
    }

    // Main signaling loop.
    loop {
        tokio::select! {
            // Read messages from client.
            result = signaling::read_message(&mut reader) => {
                match result {
                    Ok(msg) => {
                        match msg {
                            SignalMessage::Answer { sdp } => {
                                cmd_tx.send(SfuCommand::SdpAnswer { conn_id, sdp })?;
                            }
                            // Relay E2EE key exchange messages to all peers.
                            SignalMessage::KeyAnnounce { .. }
                            | SignalMessage::SenderKey { .. }
                            | SignalMessage::KeyRotated { .. } => {
                                cmd_tx.send(SfuCommand::Relay {
                                    from_id: conn_id,
                                    msg,
                                })?;
                            }
                            // VAD speaking metadata (Phase 10).
                            SignalMessage::Speaking { level, .. } => {
                                cmd_tx.send(SfuCommand::Speaking {
                                    conn_id,
                                    level,
                                })?;
                            }
                            _ => {
                                tracing::debug!(conn_id, ?msg, "Unexpected signaling message");
                            }
                        }
                    }
                    Err(_) => {
                        // Connection closed.
                        let _ = cmd_tx.send(SfuCommand::Disconnected { conn_id });
                        return Ok(());
                    }
                }
            }

            // Send messages to client.
            Some(msg) = to_client_rx.recv() => {
                if let Err(e) = signaling::write_message(&mut write_half, &msg).await {
                    tracing::debug!(conn_id, %e, "Failed to write signaling message");
                    let _ = cmd_tx.send(SfuCommand::Disconnected { conn_id });
                    return Ok(());
                }
            }
        }
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────────

/// Resolve a `host:port` string to a [`SocketAddr`], preferring IPv4.
async fn resolve_host(s: &str) -> Result<SocketAddr> {
    use tokio::net::lookup_host;
    let addrs: Vec<SocketAddr> = lookup_host(s)
        .await
        .context(format!("Failed to resolve {}", s))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .context(format!("No addresses found for {}", s))
}
