//! Multi-party SFU voice example with E2EE and signaling server support.
//!
//! # Via signaling server (recommended)
//!
//! 1. Start the signaling server:
//!    ```text
//!    cargo run -p rip-signaling -- --port 8080
//!    ```
//!
//! 2. Create a group and channel via REST API:
//!    ```text
//!    curl -X POST http://localhost:8080/api/groups -H "Content-Type: application/json" -d "{\"name\":\"My Group\"}"
//!    # Note the group id (e.g. "a1b2c3d4")
//!    curl -X POST http://localhost:8080/api/groups/a1b2c3d4/channels -H "Content-Type: application/json" -d "{\"name\":\"Voice\"}"
//!    # Note the channel id (e.g. "e5f6g7h8")
//!    ```
//!
//! 3. Start SFU host:
//!    ```text
//!    cargo run -p rip-sfu --example sfu_voice -- --host --signal-server ws://localhost:8080 \
//!        --group a1b2c3d4 --channel e5f6g7h8 --media-port 5000
//!    ```
//!
//! 4. Join as clients:
//!    ```text
//!    cargo run -p rip-sfu --example sfu_voice -- --join ws://localhost:8080 \
//!        --group a1b2c3d4 --channel e5f6g7h8 --name Alice
//!    cargo run -p rip-sfu --example sfu_voice -- --join ws://localhost:8080 \
//!        --group a1b2c3d4 --channel e5f6g7h8 --name Bob
//!    ```
//!
//! # Direct TCP mode (Phase 5-7 compatible)
//!
//! ```text
//! cargo run -p rip-sfu --example sfu_voice -- --host --signal-port 9000 --media-port 5000
//! cargo run -p rip-sfu --example sfu_voice -- --join localhost:9000 --name Alice
//! ```

use std::collections::HashMap;
use std::net::SocketAddr;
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

use str0m::media::{MediaKind, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use rip_e2ee::{Identity, KeyStore};
use rip_sfu::signaling::{self, SignalMessage};
use rip_transport::webrtc::detect_local_ip;

use futures::stream::StreamExt;
use futures::SinkExt;
use rip_signaling::protocol::{HostToServer, ServerToHost, SignalPayload};
use tokio_tungstenite::tungstenite::Message as WsMessage;

// ─── CLI ────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(name = "sfu-voice", about = "Multi-party SFU voice chat with E2EE")]
struct Args {
    /// Run as SFU host.
    #[arg(long)]
    host: bool,

    /// Join a running SFU. Value is either:
    ///   - TCP address (e.g. "localhost:9000") for direct mode
    ///   - WebSocket URL (e.g. "ws://localhost:8080") for signaling server mode
    #[arg(long)]
    join: Option<String>,

    /// Display name (client mode).
    #[arg(long, default_value = "Anonymous")]
    name: String,

    /// Signaling server WebSocket URL (host mode, e.g. "ws://localhost:8080").
    /// If not provided, uses direct TCP signaling.
    #[arg(long)]
    signal_server: Option<String>,

    /// Group ID (signaling server mode).
    #[arg(long)]
    group: Option<String>,

    /// Channel ID (signaling server mode).
    #[arg(long)]
    channel: Option<String>,

    /// SFU signaling port (direct TCP mode, host only).
    #[arg(long, default_value = "9000")]
    signal_port: u16,

    /// SFU media port (host mode).
    #[arg(long, default_value = "5000")]
    media_port: u16,

    /// Disable E2EE.
    #[arg(long)]
    no_e2ee: bool,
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

    if !args.host && args.join.is_none() {
        bail!("Specify either --host or --join <address>");
    }

    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        r.store(false, Ordering::Relaxed);
    })?;

    if args.host {
        run_host(args, running).await
    } else {
        // Detect signaling server mode vs direct TCP.
        let join_addr = args.join.as_deref().unwrap();
        if join_addr.starts_with("ws://") || join_addr.starts_with("wss://") {
            // Check if --group/--channel are provided → use session mode (Phase 9).
            if args.group.is_some() && args.channel.is_some() {
                run_session(args, running).await
            } else {
                run_client_ws(args, running).await
            }
        } else {
            run_client_tcp(args, running).await
        }
    }
}

// ─── Host mode ──────────────────────────────────────────────────────────────

async fn run_host(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    if args.signal_server.is_some() {
        run_host_ws(args, running).await
    } else {
        run_host_tcp(args, running).await
    }
}

/// Host via direct TCP (Phase 5 compatible).
async fn run_host_tcp(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    println!("\n=== SFU Host Mode (direct TCP) ===\n");

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let config = rip_sfu::SfuConfig {
        media_port: args.media_port,
        signal_port: args.signal_port,
        host_ip: None,
        stun_server: None,
        turn_server: None,
        turn_username: None,
        turn_password: None,
        ready_tx: None,
    };

    let sfu_handle = tokio::spawn(async move { rip_sfu::run_sfu(config, shutdown_rx).await });

    while running.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    println!("\nShutting down SFU...");
    let _ = shutdown_tx.send(true);
    let _ = sfu_handle.await;
    Ok(())
}

/// Host via signaling server WebSocket.
async fn run_host_ws(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    println!("\n=== SFU Host Mode (via signaling server) ===\n");

    let signal_url = args.signal_server.as_deref().unwrap();
    let group_id = args
        .group
        .as_deref()
        .context("--group required for signaling server mode")?;
    let ch_id = args
        .channel
        .as_deref()
        .context("--channel required for signaling server mode")?;

    // Connect to signaling server.
    let ws_url = format!(
        "{}/ws/host?group={}&channel={}",
        signal_url, group_id, ch_id
    );
    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .context(format!("Failed to connect to signaling server: {}", ws_url))?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();
    println!("Connected to signaling server: {}", ws_url);

    // Start the SFU media-only (no TCP signaling).
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let config = rip_sfu::SfuConfig {
        media_port: args.media_port,
        signal_port: args.signal_port,
        host_ip: None,
        stun_server: None,
        turn_server: None,
        turn_username: None,
        turn_password: None,
        ready_tx: None,
    };

    let sfu_handle = tokio::spawn(async move { rip_sfu::run_sfu(config, shutdown_rx).await });

    // Bridge approach: the SFU runs with its TCP signaling on signal_port.
    // For each client that connects via the signaling server, we create a
    // local TCP connection to the SFU and relay messages bidirectionally.
    let local_sfu_addr = format!("127.0.0.1:{}", args.signal_port);

    // Wait for SFU to start.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Single channel for all messages that need to go to the WS (heartbeats + client responses).
    let (ws_out_tx, mut ws_out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    // Heartbeat task.
    let hb_running = running.clone();
    let hb_ws_tx = ws_out_tx.clone();
    let hb_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        while hb_running.load(Ordering::Relaxed) {
            interval.tick().await;
            let pong = serde_json::to_string(&HostToServer::Pong).unwrap();
            let _ = hb_ws_tx.send(pong);
        }
    });

    // Per-client bridge state.
    let mut client_tasks: HashMap<u32, tokio::task::JoinHandle<()>> = HashMap::new();
    // Per-client senders: forward signaling server messages TO the SFU bridge.
    let mut client_bridges: HashMap<u32, tokio::sync::mpsc::UnboundedSender<String>> =
        HashMap::new();

    loop {
        if !running.load(Ordering::Relaxed) {
            break;
        }

        tokio::select! {
            msg = ws_source.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<ServerToHost>(&text) {
                            Ok(ServerToHost::ClientJoined { conn_id, name }) => {
                                tracing::info!(conn_id, %name, "Client joining via signaling server");

                                // Bridge: connect to local SFU TCP and relay.
                                let addr = local_sfu_addr.clone();
                                let (bridge_tx, mut bridge_rx) =
                                    tokio::sync::mpsc::unbounded_channel::<String>();

                                // We need a sender back to the WS for this client's responses.
                                let (resp_tx, mut resp_rx) =
                                    tokio::sync::mpsc::unbounded_channel::<String>();

                                let task = tokio::spawn(async move {
                                    let Ok(stream) = tokio::net::TcpStream::connect(&addr).await else {
                                        tracing::error!("Failed to connect to local SFU");
                                        return;
                                    };
                                    let (read_half, mut write_half) = stream.into_split();
                                    let mut reader = tokio::io::BufReader::new(read_half);

                                    // Send Join to SFU.
                                    let join_msg = SignalMessage::Join { name };
                                    if signaling::write_message(&mut write_half, &join_msg)
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }

                                    loop {
                                        tokio::select! {
                                            // Read from SFU TCP → send back to signaling server.
                                            result = signaling::read_message(&mut reader) => {
                                                match result {
                                                    Ok(msg) => {
                                                        let payload = signal_to_payload(&msg);
                                                        let json = serde_json::to_string(&payload).unwrap();
                                                        if resp_tx.send(json).is_err() {
                                                            break;
                                                        }
                                                    }
                                                    Err(_) => break,
                                                }
                                            }
                                            // Write from signaling server → SFU TCP.
                                            Some(json) = bridge_rx.recv() => {
                                                match serde_json::from_str::<SignalPayload>(&json) {
                                                    Ok(payload) => {
                                                        let msg = payload_to_signal(&payload);
                                                        if signaling::write_message(&mut write_half, &msg)
                                                            .await
                                                            .is_err()
                                                        {
                                                            break;
                                                        }
                                                    }
                                                    Err(e) => tracing::debug!(%e, "Bad bridge msg"),
                                                }
                                            }
                                        }
                                    }
                                });

                                client_tasks.insert(conn_id, task);
                                client_bridges.insert(conn_id, bridge_tx);

                                // Spawn a relay task: resp_rx → WS as ToClient.
                                let ws_tx = ws_out_tx.clone();
                                let cid = conn_id;
                                tokio::spawn(async move {
                                    while let Some(json) = resp_rx.recv().await {
                                        // Parse the payload.
                                        if let Ok(payload) = serde_json::from_str::<SignalPayload>(&json) {
                                            let host_msg = HostToServer::ToClient {
                                                conn_id: cid,
                                                msg: payload,
                                            };
                                            let _ = ws_tx.send(serde_json::to_string(&host_msg).unwrap());
                                        }
                                    }
                                });
                            }

                            Ok(ServerToHost::FromClient { conn_id, msg }) => {
                                // Forward client message to the SFU via bridge.
                                if let Some(bridge_tx) = client_bridges.get(&conn_id) {
                                    let json = serde_json::to_string(&msg).unwrap();
                                    let _ = bridge_tx.send(json);
                                }
                            }

                            Ok(ServerToHost::ClientLeft { conn_id }) => {
                                tracing::info!(conn_id, "Client left via signaling server");
                                client_bridges.remove(&conn_id);
                                if let Some(task) = client_tasks.remove(&conn_id) {
                                    task.abort();
                                }
                            }

                            Ok(ServerToHost::Ping) => {
                                let pong = serde_json::to_string(&HostToServer::Pong).unwrap();
                                let _ = ws_sink.send(WsMessage::Text(pong.into())).await;
                            }

                            Err(e) => tracing::debug!(%e, "Bad WS message from server"),
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        println!("Signaling server connection lost");
                        break;
                    }
                    _ => {}
                }
            }

            // Forward heartbeat/host messages to WS.
            Some(json) = ws_out_rx.recv() => {
                if ws_sink.send(WsMessage::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    hb_handle.abort();
    for (_, task) in client_tasks {
        task.abort();
    }
    let _ = shutdown_tx.send(true);
    let _ = sfu_handle.await;
    Ok(())
}

// ─── Unified session mode (Phase 9 — auto-host + migration) ─────────────────

/// Unified session mode: connect to `/ws/session`, handle BecomeHost / HostChanged.
/// This replaces the explicit --host / --join split for signaling server mode.
async fn run_session(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    let signal_url = args.join.as_deref().unwrap();
    let group_id = args.group.as_deref().unwrap();
    let ch_id = args.channel.as_deref().unwrap();
    let name = args.name.clone();
    let media_port = args.media_port;
    let signal_port = args.signal_port;
    let no_e2ee = args.no_e2ee;

    println!("\n=== Session Mode: {} ===", name);
    println!("  Group: {}, Channel: {}\n", group_id, ch_id);

    // Outer loop: reconnects on HostChanged.
    loop {
        if !running.load(Ordering::Relaxed) {
            break;
        }

        // Connect to signaling server /ws/session.
        let ws_url = format!(
            "{}/ws/session?group={}&channel={}&name={}&can_host=true&media_port={}&signal_port={}",
            signal_url, group_id, ch_id, name, media_port, signal_port,
        );
        let ws_result = tokio_tungstenite::connect_async(&ws_url).await;
        let (ws_stream, _) = match ws_result {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(%e, "Failed to connect to signaling server");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let (ws_sink, ws_source) = ws_stream.split();
        println!("Connected to signaling server (session mode)");

        // Channels for the client logic.
        let (to_server_tx, to_server_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (from_server_tx, from_server_rx) =
            tokio::sync::mpsc::unbounded_channel::<SignalMessage>();

        // WS reader task: reads from WS, dispatches to from_server_tx.
        // Intercepts BecomeHost / HostChanged for special handling.
        let (control_tx, mut control_rx) = tokio::sync::mpsc::unbounded_channel::<SignalPayload>();
        let ft = from_server_tx.clone();
        let ct = control_tx.clone();
        let ws_read_task = tokio::spawn(async move {
            let mut ws_source = ws_source;
            while let Some(Ok(msg)) = ws_source.next().await {
                if let WsMessage::Text(text) = msg {
                    if let Ok(payload) = serde_json::from_str::<SignalPayload>(&text) {
                        match &payload {
                            SignalPayload::BecomeHost { .. }
                            | SignalPayload::HostChanged { .. }
                            | SignalPayload::SessionEnded
                            | SignalPayload::SessionJoined
                            | SignalPayload::StandbyAssigned => {
                                if ct.send(payload).is_err() {
                                    break;
                                }
                            }
                            _ => {
                                let signal = payload_to_signal(&payload);
                                if ft.send(signal).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });

        // WS writer task.
        let mut to_server_rx = to_server_rx;
        let ws_write_task = tokio::spawn(async move {
            let mut ws_sink = ws_sink;
            while let Some(json) = to_server_rx.recv().await {
                if ws_sink.send(WsMessage::Text(json.into())).await.is_err() {
                    break;
                }
            }
        });

        // Wait for the first control message to determine our role.
        // The server always sends BecomeHost, SessionJoined, or SessionEnded.
        #[allow(dead_code)]
        enum Role {
            Host { media_port: u16, signal_port: u16 },
            Client,
            Reconnect,
            End,
        }

        let role = match control_rx.recv().await {
            Some(SignalPayload::BecomeHost {
                media_port: mp,
                signal_port: sp,
            }) => Role::Host {
                media_port: mp,
                signal_port: sp,
            },
            Some(SignalPayload::SessionJoined) => Role::Client,
            Some(SignalPayload::StandbyAssigned) => {
                println!("Designated as STANDBY host");
                Role::Client
            }
            Some(SignalPayload::SessionEnded) => {
                println!("Session ended before joining");
                Role::End
            }
            _ => {
                println!("Unexpected control message");
                Role::End
            }
        };

        match role {
            Role::Host {
                media_port: mp,
                signal_port: sp,
            } => {
                println!("*** ELECTED AS HOST ***");
                println!("  Starting SFU on media:{} signal:{}\n", mp, sp);

                let result = run_host_and_participate(
                    signal_url,
                    group_id,
                    ch_id,
                    &name,
                    mp,
                    sp,
                    no_e2ee,
                    running.clone(),
                    to_server_tx.clone(),
                    from_server_rx,
                    &mut control_rx,
                )
                .await;

                ws_read_task.abort();
                ws_write_task.abort();

                match result {
                    Ok(SessionOutcome::HostChanged) => {
                        println!("\n*** Host changed — reconnecting... ***\n");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(SessionOutcome::SessionEnded) => {
                        println!("\n*** Session ended ***");
                        break;
                    }
                    Ok(SessionOutcome::Shutdown) => break,
                    Err(e) => {
                        tracing::error!(%e, "Host session error");
                        break;
                    }
                }
            }

            Role::Client => {
                println!("Joined as regular client\n");

                let result = run_client_in_session(
                    Args {
                        host: false,
                        join: Some(signal_url.to_string()),
                        name: name.clone(),
                        signal_server: None,
                        group: Some(group_id.to_string()),
                        channel: Some(ch_id.to_string()),
                        signal_port,
                        media_port,
                        no_e2ee,
                    },
                    running.clone(),
                    to_server_tx,
                    from_server_rx,
                    &mut control_rx,
                )
                .await;

                ws_read_task.abort();
                ws_write_task.abort();

                match result {
                    Ok(SessionOutcome::HostChanged) => {
                        println!("\n*** Host changed — reconnecting... ***\n");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(SessionOutcome::SessionEnded) => {
                        println!("\n*** Session ended ***");
                        break;
                    }
                    Ok(SessionOutcome::Shutdown) => break,
                    Err(e) => {
                        tracing::error!(%e, "Client session error");
                        break;
                    }
                }
            }

            Role::Reconnect => {
                ws_read_task.abort();
                ws_write_task.abort();
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            Role::End => {
                ws_read_task.abort();
                ws_write_task.abort();
                break;
            }
        }
    }

    Ok(())
}

/// Outcome of a session participation (used for reconnect logic).
enum SessionOutcome {
    HostChanged,
    SessionEnded,
    Shutdown,
}

/// Run as host: start SFU, bridge via signaling server, AND participate in audio.
///
/// The host's own audio is handled via a DIRECT local TCP connection to the SFU,
/// NOT through the session WS. The session WS is only for control messages
/// (HostChanged, SessionEnded).
async fn run_host_and_participate(
    signal_url: &str,
    group_id: &str,
    ch_id: &str,
    name: &str,
    media_port: u16,
    signal_port: u16,
    _no_e2ee: bool,
    running: Arc<AtomicBool>,
    _to_server: tokio::sync::mpsc::UnboundedSender<String>,
    _from_server: tokio::sync::mpsc::UnboundedReceiver<SignalMessage>,
    control_rx: &mut tokio::sync::mpsc::UnboundedReceiver<SignalPayload>,
) -> Result<SessionOutcome> {
    // 1. Start the SFU locally.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<u16>();
    let config = rip_sfu::SfuConfig {
        media_port,
        signal_port,
        host_ip: None,
        stun_server: None,
        turn_server: None,
        turn_username: None,
        turn_password: None,
        ready_tx: Some(ready_tx),
    };
    let sfu_handle = tokio::spawn(async move { rip_sfu::run_sfu(config, shutdown_rx).await });
    let actual_signal_port = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .context("SFU startup timed out")?
        .context("SFU failed to start (signal port may already be in use)")?;

    // 2. Connect to signaling server as /ws/host (bridge for other clients).
    let ws_host_url = format!(
        "{}/ws/host?group={}&channel={}",
        signal_url, group_id, ch_id,
    );
    let (ws_host_stream, _) = tokio_tungstenite::connect_async(&ws_host_url)
        .await
        .context("Failed to connect as host")?;
    let (mut ws_host_sink, mut ws_host_source) = ws_host_stream.split();
    tracing::info!("Connected as /ws/host bridge");

    let local_sfu_addr = format!("127.0.0.1:{}", actual_signal_port);

    // WS out channel (host bridge messages + heartbeat).
    let (ws_out_tx, mut ws_out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    // Heartbeat.
    let hb_running = running.clone();
    let hb_tx = ws_out_tx.clone();
    let hb_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        while hb_running.load(Ordering::Relaxed) {
            interval.tick().await;
            let pong = serde_json::to_string(&HostToServer::Pong).unwrap();
            let _ = hb_tx.send(pong);
        }
    });

    // Per-client bridge state (for other clients connecting through signaling server).
    let mut client_tasks: HashMap<u32, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut client_bridges: HashMap<u32, tokio::sync::mpsc::UnboundedSender<String>> =
        HashMap::new();

    // 3. Host participates via DIRECT local TCP to the SFU (not through session WS).
    let local_stream = tokio::net::TcpStream::connect(&local_sfu_addr)
        .await
        .context("Failed to connect to local SFU as participant")?;
    let (local_read, local_write) = local_stream.into_split();
    let mut local_reader = tokio::io::BufReader::new(local_read);
    let mut local_writer = local_write;

    // Send Join for ourselves.
    signaling::write_message(
        &mut local_writer,
        &SignalMessage::Join {
            name: name.to_string(),
        },
    )
    .await?;

    // Set up local signaling channels (host ↔ own SFU).
    let (local_to_sfu_tx, mut local_to_sfu_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (local_from_sfu_tx, local_from_sfu_rx) =
        tokio::sync::mpsc::unbounded_channel::<SignalMessage>();

    // Local SFU reader → local_from_sfu_tx.
    let ft = local_from_sfu_tx;
    let local_read_task = tokio::spawn(async move {
        loop {
            match signaling::read_message(&mut local_reader).await {
                Ok(msg) => {
                    if ft.send(msg).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // local_to_sfu_rx → Local SFU writer.
    let local_write_task = tokio::spawn(async move {
        while let Some(json) = local_to_sfu_rx.recv().await {
            if let Ok(payload) = serde_json::from_str::<SignalPayload>(&json) {
                let msg = payload_to_signal(&payload);
                if signaling::write_message(&mut local_writer, &msg)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    });

    // Spawn the client audio logic in a separate task (using local SFU channels).
    let client_args = Args {
        host: false,
        join: Some(format!("localhost:{}", signal_port)),
        name: name.to_string(),
        signal_server: None,
        group: None,
        channel: None,
        signal_port,
        media_port,
        no_e2ee: _no_e2ee,
    };
    let client_running = running.clone();
    let (client_done_tx, mut client_done_rx) = tokio::sync::oneshot::channel::<Result<()>>();
    // We can't use tokio::spawn because AudioCapture is not Send.
    // Instead, we'll run the client in the current task via select!.
    // But that conflicts with the host bridge loop...
    //
    // Solution: run the client in a dedicated std::thread.
    let client_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(run_client_inner(
            client_args,
            client_running,
            local_to_sfu_tx,
            local_from_sfu_rx,
        ));
        let _ = client_done_tx.send(result);
    });

    let mut outcome = SessionOutcome::Shutdown;

    // 4. Main event loop: host bridge + control messages.
    loop {
        if !running.load(Ordering::Relaxed) {
            outcome = SessionOutcome::Shutdown;
            break;
        }

        tokio::select! {
            // Host bridge: messages from signaling server for other clients.
            msg = ws_host_source.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<ServerToHost>(&text) {
                            Ok(ServerToHost::ClientJoined { conn_id, name: cname }) => {
                                tracing::info!(conn_id, %cname, "Remote client joining");
                                let addr = local_sfu_addr.clone();
                                let (bridge_tx, mut bridge_rx) =
                                    tokio::sync::mpsc::unbounded_channel::<String>();
                                let (resp_tx, mut resp_rx) =
                                    tokio::sync::mpsc::unbounded_channel::<String>();

                                let task = tokio::spawn(async move {
                                    let Ok(stream) = tokio::net::TcpStream::connect(&addr).await else {
                                        tracing::error!("Failed to bridge to local SFU");
                                        return;
                                    };
                                    let (rh, mut wh) = stream.into_split();
                                    let mut rdr = tokio::io::BufReader::new(rh);
                                    let join_msg = SignalMessage::Join { name: cname };
                                    if signaling::write_message(&mut wh, &join_msg).await.is_err() {
                                        return;
                                    }
                                    loop {
                                        tokio::select! {
                                            result = signaling::read_message(&mut rdr) => {
                                                match result {
                                                    Ok(msg) => {
                                                        let p = signal_to_payload(&msg);
                                                        let j = serde_json::to_string(&p).unwrap();
                                                        if resp_tx.send(j).is_err() { break; }
                                                    }
                                                    Err(_) => break,
                                                }
                                            }
                                            Some(json) = bridge_rx.recv() => {
                                                if let Ok(p) = serde_json::from_str::<SignalPayload>(&json) {
                                                    let m = payload_to_signal(&p);
                                                    if signaling::write_message(&mut wh, &m).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                });
                                client_tasks.insert(conn_id, task);
                                client_bridges.insert(conn_id, bridge_tx);

                                let ws_tx = ws_out_tx.clone();
                                let cid = conn_id;
                                tokio::spawn(async move {
                                    while let Some(json) = resp_rx.recv().await {
                                        if let Ok(p) = serde_json::from_str::<SignalPayload>(&json) {
                                            let hm = HostToServer::ToClient { conn_id: cid, msg: p };
                                            let _ = ws_tx.send(serde_json::to_string(&hm).unwrap());
                                        }
                                    }
                                });
                            }
                            Ok(ServerToHost::FromClient { conn_id, msg }) => {
                                if let Some(bt) = client_bridges.get(&conn_id) {
                                    let _ = bt.send(serde_json::to_string(&msg).unwrap());
                                }
                            }
                            Ok(ServerToHost::ClientLeft { conn_id }) => {
                                client_bridges.remove(&conn_id);
                                if let Some(t) = client_tasks.remove(&conn_id) {
                                    t.abort();
                                }
                            }
                            Ok(ServerToHost::Ping) => {
                                let pong = serde_json::to_string(&HostToServer::Pong).unwrap();
                                let _ = ws_host_sink.send(WsMessage::Text(pong.into())).await;
                            }
                            Err(e) => tracing::debug!(%e, "Bad host bridge msg"),
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        tracing::warn!("Host bridge connection lost");
                        break;
                    }
                    _ => {}
                }
            }

            // WS out: host bridge messages + heartbeats.
            Some(json) = ws_out_rx.recv() => {
                if ws_host_sink.send(WsMessage::Text(json.into())).await.is_err() {
                    break;
                }
            }

            // Control messages (HostChanged, SessionEnded).
            ctrl = control_rx.recv() => {
                match ctrl {
                    Some(SignalPayload::HostChanged { reason }) => {
                        tracing::info!(%reason, "HostChanged received while hosting");
                        outcome = SessionOutcome::HostChanged;
                        break;
                    }
                    Some(SignalPayload::SessionEnded) => {
                        outcome = SessionOutcome::SessionEnded;
                        break;
                    }
                    _ => {}
                }
            }

            // Client audio thread finished.
            result = &mut client_done_rx => {
                match result {
                    Ok(Ok(())) => {
                        tracing::info!("Host participant audio ended");
                    }
                    Ok(Err(e)) => {
                        tracing::error!(%e, "Host participant audio error");
                    }
                    Err(_) => {}
                }
                break;
            }
        }
    }

    // Cleanup.
    hb_handle.abort();
    local_read_task.abort();
    local_write_task.abort();
    for (_, t) in client_tasks {
        t.abort();
    }
    running.store(false, Ordering::Relaxed);
    let _ = client_thread.join();
    let _ = shutdown_tx.send(true);
    let _ = sfu_handle.await;

    Ok(outcome)
}

/// Run as a regular client within a session, watching for HostChanged.
async fn run_client_in_session(
    args: Args,
    running: Arc<AtomicBool>,
    to_server: tokio::sync::mpsc::UnboundedSender<String>,
    from_server: tokio::sync::mpsc::UnboundedReceiver<SignalMessage>,
    control_rx: &mut tokio::sync::mpsc::UnboundedReceiver<SignalPayload>,
) -> Result<SessionOutcome> {
    // Run client_inner with control message monitoring.
    // We pass control_rx to the inner function via a wrapper.
    run_client_inner_with_control(args, running, to_server, from_server, control_rx).await
}

// ─── Client via WebSocket (signaling server) ────────────────────────────────

async fn run_client_ws(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    println!(
        "\n=== SFU Client: {} (via signaling server) ===\n",
        args.name
    );

    let signal_url = args.join.as_deref().unwrap();
    let group_id = args
        .group
        .as_deref()
        .context("--group required for signaling server mode")?;
    let ch_id = args
        .channel
        .as_deref()
        .context("--channel required for signaling server mode")?;

    // Connect to signaling server.
    let ws_url = format!(
        "{}/ws/client?group={}&channel={}&name={}",
        signal_url, group_id, ch_id, args.name
    );
    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .context(format!("Failed to connect to signaling server: {}", ws_url))?;
    let (ws_sink, ws_source) = ws_stream.split();
    println!("Connected to signaling server");

    // Wrap WS into channels that match the TCP-based client's interface.
    let (to_server_tx, mut to_server_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (from_server_tx, from_server_rx) = tokio::sync::mpsc::unbounded_channel::<SignalMessage>();

    // WS reader task.
    let ft = from_server_tx.clone();
    let ws_read_task = tokio::spawn(async move {
        let mut ws_source = ws_source;
        while let Some(Ok(msg)) = ws_source.next().await {
            if let WsMessage::Text(text) = msg {
                if let Ok(payload) = serde_json::from_str::<SignalPayload>(&text) {
                    let signal = payload_to_signal(&payload);
                    if ft.send(signal).is_err() {
                        break;
                    }
                }
            }
        }
    });

    // WS writer task.
    let ws_write_task = tokio::spawn(async move {
        let mut ws_sink = ws_sink;
        while let Some(json) = to_server_rx.recv().await {
            if ws_sink.send(WsMessage::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    // Run the same client logic as TCP mode, but using the channels.
    let result = run_client_inner(args, running, to_server_tx, from_server_rx).await;

    ws_read_task.abort();
    ws_write_task.abort();

    result
}

// ─── Client via direct TCP ──────────────────────────────────────────────────

async fn run_client_tcp(args: Args, running: Arc<AtomicBool>) -> Result<()> {
    println!("\n=== SFU Client: {} (direct TCP) ===\n", args.name);

    let signal_addr = args.join.as_deref().unwrap();

    let stream = tokio::net::TcpStream::connect(signal_addr)
        .await
        .context(format!("Failed to connect to SFU at {}", signal_addr))?;
    let (read_half, write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);
    let mut writer = write_half;

    // Send Join.
    signaling::write_message(
        &mut writer,
        &SignalMessage::Join {
            name: args.name.clone(),
        },
    )
    .await?;

    // Wrap into channels.
    let (to_server_tx, mut to_server_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (from_server_tx, from_server_rx) = tokio::sync::mpsc::unbounded_channel::<SignalMessage>();

    // TCP reader task.
    let tcp_read = tokio::spawn(async move {
        loop {
            match signaling::read_message(&mut reader).await {
                Ok(msg) => {
                    if from_server_tx.send(msg).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // TCP writer task.
    let tcp_write = tokio::spawn(async move {
        while let Some(json) = to_server_rx.recv().await {
            if let Ok(payload) = serde_json::from_str::<SignalPayload>(&json) {
                let msg = payload_to_signal(&payload);
                if signaling::write_message(&mut writer, &msg).await.is_err() {
                    break;
                }
            }
        }
    });

    let result = run_client_inner(args, running, to_server_tx, from_server_rx).await;

    tcp_read.abort();
    tcp_write.abort();

    result
}

// ─── Shared client logic ────────────────────────────────────────────────────

/// Client inner with optional control channel for session lifecycle events.
async fn run_client_inner_with_control(
    args: Args,
    running: Arc<AtomicBool>,
    to_server: tokio::sync::mpsc::UnboundedSender<String>,
    from_server: tokio::sync::mpsc::UnboundedReceiver<SignalMessage>,
    control_rx: &mut tokio::sync::mpsc::UnboundedReceiver<SignalPayload>,
) -> Result<SessionOutcome> {
    match run_client_inner_impl(args, running, to_server, from_server, Some(control_rx)).await {
        Ok(Some(outcome)) => Ok(outcome),
        Ok(None) => Ok(SessionOutcome::Shutdown),
        Err(e) => Err(e),
    }
}

async fn run_client_inner(
    args: Args,
    running: Arc<AtomicBool>,
    to_server: tokio::sync::mpsc::UnboundedSender<String>,
    from_server: tokio::sync::mpsc::UnboundedReceiver<SignalMessage>,
) -> Result<()> {
    run_client_inner_impl(args, running, to_server, from_server, None)
        .await
        .map(|_| ())
}

async fn run_client_inner_impl(
    args: Args,
    running: Arc<AtomicBool>,
    to_server: tokio::sync::mpsc::UnboundedSender<String>,
    mut from_server: tokio::sync::mpsc::UnboundedReceiver<SignalMessage>,
    mut control_rx: Option<&mut tokio::sync::mpsc::UnboundedReceiver<SignalPayload>>,
) -> Result<Option<SessionOutcome>> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let e2ee_enabled = !args.no_e2ee;

    // Helper: send a SignalPayload to the server.
    let send_payload = |payload: &SignalPayload| {
        let json = serde_json::to_string(payload).unwrap();
        let _ = to_server.send(json);
    };

    // Read Welcome (our ID).
    let welcome = from_server
        .recv()
        .await
        .context("Connection closed before Welcome")?;
    let my_id = match welcome {
        SignalMessage::Welcome { id } => {
            println!("Assigned ID: {}", id);
            id
        }
        _ => bail!("Expected Welcome, got {:?}", welcome),
    };

    // Read SDP offer from SFU.
    let offer_msg = from_server
        .recv()
        .await
        .context("Connection closed before Offer")?;
    let offer_b64 = match offer_msg {
        SignalMessage::Offer { sdp } => sdp,
        _ => bail!("Expected Offer, got {:?}", offer_msg),
    };

    // ── Create Rtc and accept offer ─────────────────────────────────
    let offer_json = b64.decode(&offer_b64).context("Invalid offer base64")?;
    let offer = serde_json::from_slice(&offer_json).context("Invalid offer JSON")?;

    let mut rtc = Rtc::new(Instant::now());

    let local_ip = detect_local_ip()?;
    let udp_socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    let udp_local = udp_socket.local_addr()?;
    let candidate_addr: SocketAddr = (local_ip, udp_local.port()).into();
    rtc.add_local_candidate(Candidate::host(candidate_addr, "udp")?);

    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .context("Failed to accept SDP offer")?;

    let answer_json = serde_json::to_vec(&answer)?;
    let answer_b64 = b64.encode(&answer_json);

    send_payload(&SignalPayload::Answer { sdp: answer_b64 });
    println!("SDP exchanged. Connecting...\n");

    // ── Audio I/O ───────────────────────────────────────────────────
    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (mut capture_prod, mut capture_cons) = capture_rb.split();

    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 40);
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

    // ── Codec ───────────────────────────────────────────────────────
    let mut encoder = OpusEncoder::new()?;
    let mut pcm_in = vec![0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];

    let mut decoders: HashMap<str0m::media::Mid, OpusDecoder> = HashMap::new();
    let mut pcm_out = vec![0f32; FRAME_SIZE];

    // ── E2EE ────────────────────────────────────────────────────────
    let identity = if e2ee_enabled {
        Some(Identity::generate())
    } else {
        None
    };
    let mut key_store = if e2ee_enabled {
        Some(KeyStore::new(my_id))
    } else {
        None
    };
    let mut peer_dh_keys: HashMap<u32, [u8; 32]> = HashMap::new();
    // TOFU: remember peer signing keys; warn if they change.
    let mut peer_signing_keys: HashMap<u32, [u8; 32]> = HashMap::new();

    if let Some(ref id) = identity {
        println!("E2EE ENABLED — AES-256-GCM + X25519 DH key exchange (signed)");
        println!("  Payload overhead: {} bytes/frame", rip_e2ee::OVERHEAD);

        let sig = id.sign_key_announce();
        send_payload(&SignalPayload::KeyAnnounce {
            id: my_id,
            dh_public: b64.encode(id.dh_public_bytes()),
            signing_public: b64.encode(id.signing_public_bytes()),
            signature: Some(b64.encode(sig)),
            identity_public: None,
        });
    } else {
        println!("E2EE disabled (--no-e2ee)");
    }

    let mut decrypt_failures: u64 = 0;
    let mut send_mid: Option<str0m::media::Mid> = None;
    let mut out_media_numer: u64 = 0;
    let mut connected = false;
    let mut frames_sent: u64 = 0;
    let mut frames_recv: u64 = 0;
    let mut next_stats = Instant::now() + Duration::from_secs(5);

    let mut udp_buf = vec![0u8; 2000];

    // ── Client-side VAD (Phase 10) ─────────────────────────────────
    /// RMS threshold below which we consider silence (tuned for typical mic input).
    const VAD_THRESHOLD: f32 = 0.008;
    /// How many consecutive silent frames before we transition to not-speaking.
    const VAD_HOLDOVER_FRAMES: u32 = 10; // 10 × 20ms = 200ms holdover
    /// How often to send Speaking updates to the SFU (even when speaking continuously).
    const VAD_REPORT_INTERVAL: Duration = Duration::from_millis(100);
    let mut vad_speaking = false;
    let mut vad_silent_frames: u32 = 0;
    let mut vad_last_report = Instant::now();
    let mut vad_last_level: f32 = 0.0;

    println!("=== Waiting for ICE + DTLS... ===\n");

    // ── Main loop ───────────────────────────────────────────────────
    loop {
        if !running.load(Ordering::Relaxed) || !rtc.is_alive() {
            break;
        }

        // ── Send captured audio ─────────────────────────────────
        if connected {
            if let Some(mid) = send_mid {
                while capture_cons.occupied_len() >= FRAME_SIZE {
                    let read = capture_cons.pop_slice(&mut pcm_in);
                    debug_assert_eq!(read, FRAME_SIZE);

                    // ── VAD: compute RMS energy of this frame ──────────
                    let sum_sq: f32 = pcm_in.iter().map(|s| s * s).sum();
                    let rms = (sum_sq / FRAME_SIZE as f32).sqrt();

                    if rms > VAD_THRESHOLD {
                        vad_silent_frames = 0;
                        if !vad_speaking {
                            vad_speaking = true;
                        }
                    } else {
                        vad_silent_frames += 1;
                        if vad_speaking && vad_silent_frames >= VAD_HOLDOVER_FRAMES {
                            vad_speaking = false;
                        }
                    }

                    // Report level to SFU periodically.
                    let level = if vad_speaking { rms.min(1.0) } else { 0.0 };
                    let now_vad = Instant::now();
                    if level != vad_last_level
                        || now_vad.duration_since(vad_last_report) >= VAD_REPORT_INTERVAL
                    {
                        vad_last_level = level;
                        vad_last_report = now_vad;
                        send_payload(&SignalPayload::Speaking { id: my_id, level });
                    }
                    // ── End VAD ────────────────────────────────────────

                    let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;

                    let payload: Vec<u8> = if let Some(ref mut ks) = key_store {
                        ks.encrypt(&opus_buf[..encoded_len])
                    } else {
                        opus_buf[..encoded_len].to_vec()
                    };

                    if let Some(writer) = rtc.writer(mid) {
                        let pt_and_rate = {
                            writer
                                .payload_params()
                                .next()
                                .map(|p| (p.pt(), p.spec().clock_rate))
                        };
                        if let Some((pt, clock_rate)) = pt_and_rate {
                            let media_time = MediaTime::new(out_media_numer, clock_rate);
                            writer.write(pt, Instant::now(), media_time, payload).ok();
                            out_media_numer += FRAME_SIZE as u64;
                            frames_sent += 1;
                        }
                    }
                }
            }
        } else {
            while capture_cons.occupied_len() >= FRAME_SIZE {
                capture_cons.pop_slice(&mut pcm_in);
            }
        }

        // ── Drain Rtc outputs ───────────────────────────────────
        let _ = rtc.handle_input(Input::Timeout(Instant::now()));
        let timeout = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,

                Ok(Output::Transmit(t)) => {
                    if let Err(e) = udp_socket.send_to(&t.contents, t.destination).await {
                        if e.raw_os_error() != Some(10054) {
                            tracing::debug!(%e, "send error");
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
                                    println!("=== Connected to SFU! ===");
                                }
                            }
                            IceConnectionState::Disconnected => {
                                println!("=== Disconnected from SFU ===");
                                connected = false;
                            }
                            _ => {}
                        }
                    }

                    Event::MediaAdded(media) => {
                        if media.kind == MediaKind::Audio && media.direction.is_sending() {
                            send_mid = Some(media.mid);
                        }
                    }

                    Event::MediaData(data) => {
                        let opus_data: Option<Vec<u8>> = if let Some(ref ks) = key_store {
                            match ks.decrypt(&data.data) {
                                Ok(plaintext) => Some(plaintext),
                                Err(_) => {
                                    decrypt_failures += 1;
                                    if decrypt_failures <= 5 {
                                        tracing::warn!(
                                            mid = ?data.mid,
                                            failures = decrypt_failures,
                                            "E2EE decrypt failed"
                                        );
                                    }
                                    None
                                }
                            }
                        } else {
                            Some(data.data.to_vec())
                        };

                        if let Some(opus_payload) = opus_data {
                            let decoder = decoders.entry(data.mid).or_insert_with(|| {
                                OpusDecoder::new().expect("Failed to create Opus decoder")
                            });
                            match decoder.decode(&opus_payload, &mut pcm_out) {
                                Ok(samples) => {
                                    playback_prod.push_slice(&pcm_out[..samples]);
                                    frames_recv += 1;
                                }
                                Err(e) => tracing::debug!(%e, "Opus decode error"),
                            }
                        }
                    }

                    _ => {}
                },

                Err(e) => {
                    tracing::error!(%e, "Rtc error");
                    break Instant::now();
                }
            }
        };

        // ── Stats ───────────────────────────────────────────────
        let now = Instant::now();
        if now >= next_stats {
            next_stats = now + Duration::from_secs(5);
            let peers = key_store.as_ref().map(|ks| ks.peer_count()).unwrap_or(0);
            tracing::info!(
                sent = frames_sent,
                recv = frames_recv,
                sources = decoders.len(),
                decrypt_failures,
                e2ee = e2ee_enabled,
                e2ee_peers = peers,
                "Stats"
            );
        }

        // ── Wait for input ──────────────────────────────────────
        let duration = if timeout > now {
            timeout.duration_since(now).min(Duration::from_millis(5))
        } else {
            Duration::ZERO
        };

        tokio::select! {
            result = udp_socket.recv_from(&mut udp_buf) => {
                match result {
                    Ok((n, source)) => {
                        let input = Input::Receive(
                            Instant::now(),
                            Receive {
                                proto: Protocol::Udp,
                                source,
                                destination: candidate_addr,
                                contents: (&udp_buf[..n]).try_into().unwrap(),
                            },
                        );
                        if let Err(e) = rtc.handle_input(input) {
                            tracing::debug!(%e, "handle_input error");
                        }
                    }
                    Err(e) => {
                        if e.raw_os_error() != Some(10054) {
                            tracing::debug!(%e, "recv error");
                        }
                    }
                }
            }

            msg = from_server.recv() => {
                match msg {
                    Some(signal_msg) => {
                        handle_signaling_msg(
                            &signal_msg, my_id, &identity, &mut key_store,
                            &mut peer_dh_keys, &mut peer_signing_keys,
                            &to_server, &b64,
                        );
                    }
                    None => {
                        println!("Signaling connection lost");
                        break;
                    }
                }
            }

            _ = tokio::time::sleep(duration) => {
                rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
        }

        // Check for control messages (non-blocking) if we have a control channel.
        if let Some(ref mut ctrl) = control_rx {
            match ctrl.try_recv() {
                Ok(SignalPayload::HostChanged { reason }) => {
                    println!("*** Host changed: {} ***", reason);
                    return Ok(Some(SessionOutcome::HostChanged));
                }
                Ok(SignalPayload::BecomeHost { .. }) => {
                    println!("*** Promoted to host ***");
                    return Ok(Some(SessionOutcome::HostChanged));
                }
                Ok(SignalPayload::SessionEnded) => {
                    println!("*** Session ended ***");
                    return Ok(Some(SessionOutcome::SessionEnded));
                }
                _ => {}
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

    Ok(None)
}

// ─── Signaling message handler ──────────────────────────────────────────────

fn handle_signaling_msg(
    msg: &SignalMessage,
    my_id: u32,
    identity: &Option<Identity>,
    key_store: &mut Option<KeyStore>,
    peer_dh_keys: &mut HashMap<u32, [u8; 32]>,
    peer_signing_keys: &mut HashMap<u32, [u8; 32]>,
    to_server: &tokio::sync::mpsc::UnboundedSender<String>,
    b64: &base64::engine::GeneralPurpose,
) {
    let send = |payload: &SignalPayload| {
        let _ = to_server.send(serde_json::to_string(payload).unwrap());
    };

    match msg {
        SignalMessage::ParticipantJoined { id, name } => {
            println!("  {} ({}) joined", name, id);
            if let Some(ref my_identity) = identity {
                let sig = my_identity.sign_key_announce();
                send(&SignalPayload::KeyAnnounce {
                    id: my_id,
                    dh_public: b64.encode(my_identity.dh_public_bytes()),
                    signing_public: b64.encode(my_identity.signing_public_bytes()),
                    signature: Some(b64.encode(sig)),
                    identity_public: None,
                });
            }
        }

        SignalMessage::ParticipantLeft { id } => {
            println!("  Participant {} left", id);
            peer_dh_keys.remove(id);
            peer_signing_keys.remove(id);

            if let Some(ref mut ks) = key_store {
                ks.remove_peer(*id);
                ks.rotate();
                send(&SignalPayload::KeyRotated {
                    id: my_id,
                    epoch: ks.my_epoch(),
                });

                if let Some(ref my_identity) = identity {
                    for (&peer_id, peer_dh_pub) in peer_dh_keys.iter() {
                        let shared = my_identity.dh_shared_secret(peer_dh_pub);
                        let wrapped =
                            KeyStore::wrap_key(ks.my_sender_key(), ks.my_epoch(), &shared);
                        send(&SignalPayload::SenderKey {
                            from_id: my_id,
                            to_id: peer_id,
                            epoch: ks.my_epoch(),
                            wrapped_key: b64.encode(&wrapped),
                        });
                    }
                }
            }
        }

        SignalMessage::KeyAnnounce {
            id: peer_id,
            dh_public,
            signing_public,
            signature,
            identity_public: _,
        } => {
            if *peer_id == my_id {
                return;
            }

            // Decode DH and signing public keys.
            let Ok(dh_bytes) = b64.decode(dh_public) else {
                return;
            };
            if dh_bytes.len() != 32 {
                return;
            }
            let Ok(sign_bytes) = b64.decode(signing_public) else {
                return;
            };
            if sign_bytes.len() != 32 {
                return;
            }

            let mut dh_pub = [0u8; 32];
            dh_pub.copy_from_slice(&dh_bytes);
            let mut sign_pub = [0u8; 32];
            sign_pub.copy_from_slice(&sign_bytes);

            // ── Signature verification (MITM protection) ────────────
            if let Some(sig_b64) = signature {
                let Ok(sig_bytes) = b64.decode(sig_b64) else {
                    tracing::warn!(
                        peer_id,
                        "KeyAnnounce has invalid signature encoding — rejected"
                    );
                    return;
                };
                if sig_bytes.len() != 64 {
                    tracing::warn!(peer_id, "KeyAnnounce signature wrong length — rejected");
                    return;
                }
                let mut sig = [0u8; 64];
                sig.copy_from_slice(&sig_bytes);

                if !Identity::verify_key_announce(&dh_pub, &sign_pub, &sig) {
                    tracing::error!(
                        peer_id,
                        "KeyAnnounce SIGNATURE VERIFICATION FAILED — possible MITM attack! Rejecting key."
                    );
                    println!(
                        "  ⚠ SECURITY WARNING: KeyAnnounce from {} failed signature verification!",
                        peer_id
                    );
                    return;
                }
                tracing::info!(peer_id, "KeyAnnounce signature verified ✓");
            } else {
                tracing::error!(peer_id, "KeyAnnounce unsigned — rejecting (possible MITM)");
                return;
            }

            // ── TOFU: trust on first use ────────────────────────────
            if let Some(known_sign_key) = peer_signing_keys.get(peer_id) {
                if *known_sign_key != sign_pub {
                    tracing::error!(
                        peer_id,
                        "IDENTITY KEY CHANGED for peer {}! This could indicate a MITM attack.",
                        peer_id
                    );
                    println!(
                        "  ⚠ SECURITY WARNING: Identity key for peer {} has CHANGED!",
                        peer_id
                    );
                    println!("    This could mean someone is intercepting your communication.");
                    println!("    Verify the safety number with the other participant.");
                    // Still accept (like Signal's TOFU), but warn loudly.
                }
            }
            peer_signing_keys.insert(*peer_id, sign_pub);

            // ── Print safety number for verification ────────────────
            if let Some(ref my_identity) = identity {
                let sn = Identity::safety_number(&my_identity.signing_public_bytes(), &sign_pub);
                println!("  Safety number with peer {}: {}", peer_id, sn);
            }

            peer_dh_keys.insert(*peer_id, dh_pub);

            if let (Some(ref my_identity), Some(ks)) = (identity, key_store.as_ref()) {
                let shared = my_identity.dh_shared_secret(&dh_pub);
                let wrapped = KeyStore::wrap_key(ks.my_sender_key(), ks.my_epoch(), &shared);
                send(&SignalPayload::SenderKey {
                    from_id: my_id,
                    to_id: *peer_id,
                    epoch: ks.my_epoch(),
                    wrapped_key: b64.encode(&wrapped),
                });
            }
        }

        SignalMessage::SenderKey {
            from_id,
            to_id,
            epoch,
            wrapped_key,
        } => {
            if *to_id != my_id {
                return;
            }
            let Some(ref my_identity) = identity else {
                return;
            };
            let Some(ref mut ks) = key_store else { return };
            let Some(peer_dh_pub) = peer_dh_keys.get(from_id) else {
                return;
            };
            let Ok(wrapped_bytes) = b64.decode(wrapped_key) else {
                return;
            };

            let shared = my_identity.dh_shared_secret(peer_dh_pub);
            match KeyStore::unwrap_key(&wrapped_bytes, *epoch, &shared) {
                Ok(sender_key) => {
                    ks.add_peer_key(*from_id, *epoch, sender_key);
                    println!("  E2EE key received from {} (epoch {})", from_id, epoch);
                }
                Err(e) => tracing::warn!(from_id, %e, "Failed to unwrap sender key"),
            }
        }

        SignalMessage::KeyRotated { .. } => {}

        SignalMessage::ActiveSpeakers { ref speakers } => {
            tracing::debug!(?speakers, "Active speakers updated");
        }

        // Speaking messages from other clients are relayed but we don't need to act on them.
        SignalMessage::Speaking { .. } => {}

        _ => {
            tracing::debug!(?msg, "Signaling message");
        }
    }
}

// ─── Protocol conversion helpers ────────────────────────────────────────────

/// Convert SignalMessage (SFU protocol) to SignalPayload (signaling server protocol).
fn signal_to_payload(msg: &SignalMessage) -> SignalPayload {
    // Both types have identical JSON representations.
    let json = serde_json::to_string(msg).unwrap();
    serde_json::from_str(&json).unwrap()
}

/// Convert SignalPayload (signaling server protocol) to SignalMessage (SFU protocol).
fn payload_to_signal(payload: &SignalPayload) -> SignalMessage {
    let json = serde_json::to_string(payload).unwrap();
    serde_json::from_str(&json).unwrap()
}
