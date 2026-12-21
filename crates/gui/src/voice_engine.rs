//! Voice engine: runs as an iced Subscription, communicates via channels.
//!
//! Ported from `sfu_voice.rs` — same WebRTC/audio/E2EE logic, but driven
//! by `VoiceCommand` messages instead of CLI args.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::Engine;
use futures::stream::StreamExt;
use futures::SinkExt;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use tokio::sync::mpsc;

use rip_audio::capture::AudioCapture;
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::dsp::PlaybackProcessor;
use rip_audio::playback::AudioPlayback;
use rip_audio::voice_pipeline::{VoicePipeline, VoicePipelineConfig};

use rip_e2ee::{Identity, KeyStore};
use rip_sfu::signaling::{self, SignalMessage};
use rip_signaling::protocol::{HostToServer, ServerToHost, SignalPayload};
use rip_transport::webrtc::detect_local_ip;

use str0m::media::{MediaKind, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Build a WS request with an optional `X-Beta-Key` header.
fn ws_request_with_beta_key(
    url: &str,
    beta_key: Option<&str>,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>> {
    let mut req = url.into_client_request()?;
    if let Some(key) = beta_key {
        req.headers_mut().insert(
            "X-Beta-Key",
            key.parse().context("invalid beta key header value")?,
        );
    }
    Ok(req)
}

// ─── Public types ────────────────────────────────────────────────────────────

/// Carries spent-nonce state for the host-side second enforcement gate.
///
/// Shared via `Arc` so state persists across host reconnect iterations without
/// cloning the full nonce list on each reconnect.
#[derive(Debug, Clone)]
pub struct HostNonceContext {
    /// Credentials directory for persisting spent nonces to disk.
    pub credentials_dir: std::path::PathBuf,
    /// Group public key (identifies the credential file on disk).
    pub group_pk: [u8; 32],
    /// In-memory list shared across host reconnect iterations.
    pub spent_nonces: std::sync::Arc<tokio::sync::Mutex<Vec<rip_identity::storage::SpentNonce>>>,
}

impl HostNonceContext {
    pub fn new(
        credentials_dir: std::path::PathBuf,
        group_pk: [u8; 32],
        initial_nonces: Vec<rip_identity::storage::SpentNonce>,
    ) -> Self {
        Self {
            credentials_dir,
            group_pk,
            spent_nonces: std::sync::Arc::new(tokio::sync::Mutex::new(initial_nonces)),
        }
    }
}

/// Audio device and volume configuration passed when joining a session.
#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_volume: f32,
    pub output_volume: f32,
    /// Optional STUN server (e.g. "stun.l.google.com:19302") for NAT traversal.
    pub stun_server: Option<String>,
    /// VAD gate: true = Voice Activity (gate transmit by speech), false = PTT (always when unmuted).
    pub vad_gate_enabled: bool,
    /// Adaptive speech detector aggressiveness derived from the sensitivity slider.
    pub vad_sensitivity: f32,
    /// Enable live echo cancellation for speaker use.
    pub echo_cancellation: bool,
    /// Explicit laptop-speaker mode that favors reliable transmit blocking over
    /// open-speaker full duplex.
    pub speaker_safe_mode: bool,
    /// Noise suppression strength (0.0-1.0).
    pub noise_suppression_amount: f32,
}

/// Commands from the GUI to the voice engine.
#[derive(Debug, Clone)]
pub enum VoiceCommand {
    JoinSession {
        signal_url: String,
        group_id: String,
        channel_id: String,
        name: String,
        can_host: bool,
        no_e2ee: bool,
        audio_config: AudioConfig,
        /// Opaque room hash (decentralized mode). When set, overrides group_id/channel_id.
        room_hash: Option<String>,
        /// Server bearer token for authentication.
        server_token: Option<String>,
        /// Local SFU media port (0 = pick any available).
        media_port: u16,
        /// Local SFU signaling port.
        signal_port: u16,
        /// Persistent identity public key (from identity.key). Announced to peers via
        /// KeyAnnounce so they can use it for credential/delegation issuance, ensuring
        /// roles survive session restarts.
        identity_pk: Option<[u8; 32]>,
        /// Host-side spent-nonce context. Present when joining as a potential host
        /// of a local group. Used to enforce the second gate on `PresentInvite`
        /// messages and to hand off the nonce list on host migration.
        host_nonce_context: Option<HostNonceContext>,
        /// Beta key for signaling server gating.
        beta_key: Option<String>,
    },
    LeaveSession,
    SetMuted(bool),
    SetDeafened(bool),
    SetInputVolume(f32),
    SetOutputVolume(f32),
    SetInputDevice(Option<String>),
    SetOutputDevice(Option<String>),
    /// Enable or disable VAD-based transmission gating.
    /// Enabled for Voice Activity mode, disabled for Push-to-Talk.
    SetVadGate(bool),
    /// Adjust adaptive speech detector aggressiveness.
    SetVadSensitivity(f32),
    /// Enable or disable echo cancellation.
    SetEchoCancellation(bool),
    /// Enable or disable laptop speaker mode.
    SetSpeakerSafeMode(bool),
    /// Adjust noise suppression strength.
    SetNoiseSuppressionAmount(f32),
    /// Adjust a remote participant's local playback volume.
    SetUserVolume {
        id: u32,
        volume: f32,
    },
    /// Send a pre-serialized signaling payload (role changes, revocations, etc.)
    SendSignalPayload(String),
}

/// Device-change messages forwarded to the audio thread.
enum AudioDeviceChange {
    Input(Option<String>),
    Output(Option<String>),
}

/// Events from the voice engine to the GUI.
#[derive(Debug, Clone)]
pub enum VoiceEvent {
    /// Engine is ready; provides command sender.
    Ready(mpsc::UnboundedSender<VoiceCommand>),
    /// Successfully connected to SFU.
    Connected { my_id: u32, is_host: bool },
    /// Disconnected from session.
    Disconnected { reason: String },
    /// A participant joined.
    ParticipantJoined { id: u32, name: String },
    /// A participant left.
    ParticipantLeft { id: u32 },
    /// Speaking level changed for a participant.
    SpeakingChanged { id: u32, level: f32 },
    /// Active speaker set updated.
    ActiveSpeakersUpdated { speakers: Vec<u32> },
    /// Periodic stats update.
    StatsUpdate {
        frames_sent: u64,
        frames_recv: u64,
        e2ee_peers: usize,
        decrypt_failures: u64,
    },
    /// Host changed — reconnecting.
    HostChanged { reason: String },
    /// Session ended.
    SessionEnded,
    /// Error occurred.
    Error { message: String },

    // ── Decentralized identity events ──────────────────────────────
    /// A membership credential was received from the host.
    CredentialReceived {
        credential: rip_identity::credential::MemberCredential,
        delegation: Option<rip_identity::delegation::AdminDelegation>,
    },
    /// An admin delegation was received.
    DelegationReceived {
        delegation: rip_identity::delegation::AdminDelegation,
    },
    /// This member was revoked from the group.
    Revoked {
        notice: rip_identity::revocation::RevocationNotice,
    },
    /// A role change was applied.
    RoleChanged {
        assignment: rip_identity::role::RoleAssignment,
    },
    /// A peer's verified signing public key (from KeyAnnounce).
    PeerIdentityVerified {
        id: u32,
        signing_pk: [u8; 32],
        /// Persistent identity key announced alongside the session key, if provided.
        identity_pk: Option<[u8; 32]>,
    },
    /// A peer presented their signed membership credential.
    PeerCredentialPresented {
        credential: rip_identity::credential::MemberCredential,
        sender_id: Option<u32>,
        delegation: Option<rip_identity::delegation::AdminDelegation>,
    },
    /// A signaling payload for the GUI (e.g. ChatMessage).
    SignalPayload(SignalPayload),
}

// ─── Subscription entry point ────────────────────────────────────────────────

/// Create an iced Subscription that runs the voice engine.
pub fn subscription() -> iced::Subscription<VoiceEvent> {
    iced::Subscription::run(engine_stream)
}

fn engine_stream() -> impl futures::Stream<Item = VoiceEvent> {
    iced::stream::channel(
        64,
        |mut output: futures::channel::mpsc::Sender<VoiceEvent>| async move {
            use futures::SinkExt;

            // Create command channel and send the sender to the GUI.
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<VoiceCommand>();
            let _ = output.send(VoiceEvent::Ready(cmd_tx)).await;

            // Main engine loop: wait for JoinSession, run session, repeat.
            loop {
                let join = match cmd_rx.recv().await {
                    Some(cmd @ VoiceCommand::JoinSession { .. }) => cmd,
                    Some(_) => continue, // ignore non-join commands when idle
                    None => return,      // channel closed, GUI shutting down
                };

                let VoiceCommand::JoinSession {
                    signal_url,
                    group_id,
                    channel_id,
                    name,
                    can_host,
                    no_e2ee,
                    audio_config,
                    room_hash,
                    server_token,
                    media_port: cli_media_port,
                    signal_port: cli_signal_port,
                    identity_pk,
                    host_nonce_context,
                    beta_key,
                } = join
                else {
                    continue;
                };

                // Run session (with reconnect loop for host changes).
                run_session_loop(
                    &signal_url,
                    &group_id,
                    &channel_id,
                    &name,
                    can_host,
                    no_e2ee,
                    &audio_config,
                    room_hash.as_deref(),
                    server_token.as_deref(),
                    cli_media_port,
                    cli_signal_port,
                    identity_pk,
                    host_nonce_context.as_ref(),
                    beta_key.as_deref(),
                    &mut cmd_rx,
                    &mut output,
                )
                .await;

                let _ = output
                    .send(VoiceEvent::Disconnected {
                        reason: "Session ended".into(),
                    })
                    .await;
            }
        },
    )
}

// ─── Session loop (reconnects on host change) ────────────────────────────────

async fn run_session_loop(
    signal_url: &str,
    group_id: &str,
    channel_id: &str,
    name: &str,
    can_host: bool,
    no_e2ee: bool,
    audio_config: &AudioConfig,
    room_hash: Option<&str>,
    server_token: Option<&str>,
    sfu_media_port: u16,
    sfu_signal_port: u16,
    identity_pk: Option<[u8; 32]>,
    host_nonce_context: Option<&HostNonceContext>,
    beta_key: Option<&str>,
    cmd_rx: &mut mpsc::UnboundedReceiver<VoiceCommand>,
    output: &mut futures::channel::mpsc::Sender<VoiceEvent>,
) {
    let running = Arc::new(AtomicBool::new(true));
    /// Max consecutive connection failures before giving up (e.g. during migration).
    const MAX_CONNECT_RETRIES: u32 = 5;
    let mut consecutive_connect_failures: u32 = 0;

    loop {
        tracing::info!("Session loop iteration start");
        if !running.load(Ordering::Relaxed) {
            tracing::info!("Session loop: running=false, exiting");
            break;
        }

        // Check for LeaveSession before connecting.
        if let Ok(VoiceCommand::LeaveSession) = cmd_rx.try_recv() {
            tracing::info!("Session loop: LeaveSession received, exiting");
            break;
        }

        // Connect to /ws/session. Prefer room hash if available.
        tracing::info!(
            group_id = %group_id, channel_id = %channel_id,
            can_host, "Connecting to /ws/session"
        );
        let encoded_name = urlencoding::encode(name);
        let ws_url = if let Some(hash) = room_hash {
            let mut url = format!(
                "{}/ws/session?room={}&name={}&can_host={}&media_port={}&signal_port={}",
                signal_url, hash, encoded_name, can_host, sfu_media_port, sfu_signal_port,
            );
            if let Some(token) = server_token {
                url.push_str(&format!("&auth={}", token));
            }
            url
        } else {
            format!(
                "{}/ws/session?group={}&channel={}&name={}&can_host={}&media_port={}&signal_port={}",
                signal_url, group_id, channel_id, encoded_name, can_host, sfu_media_port, sfu_signal_port,
            )
        };

        let ws_req = match ws_request_with_beta_key(&ws_url, beta_key) {
            Ok(r) => r,
            Err(e) => {
                let _ = output
                    .send(VoiceEvent::Error {
                        message: format!("Bad WS URL: {e}"),
                    })
                    .await;
                break;
            }
        };
        let ws_result = tokio_tungstenite::connect_async(ws_req).await;
        let (ws_stream, _) = match ws_result {
            Ok(s) => {
                consecutive_connect_failures = 0;
                tracing::info!("Connected to /ws/session — waiting for first message");
                s
            }
            Err(e) => {
                consecutive_connect_failures += 1;
                tracing::warn!(%e, attempt = consecutive_connect_failures, "Connection to /ws/session failed");
                let msg = if consecutive_connect_failures >= MAX_CONNECT_RETRIES {
                    format!(
                        "Connection failed: {} (gave up after {} attempts)",
                        e, MAX_CONNECT_RETRIES
                    )
                } else {
                    format!("Connection failed: {}", e)
                };
                let _ = output.send(VoiceEvent::Error { message: msg }).await;
                if consecutive_connect_failures >= MAX_CONNECT_RETRIES {
                    tracing::error!(
                        attempts = consecutive_connect_failures,
                        "Migration: connection failed too many times — giving up"
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let (ws_sink, ws_source) = ws_stream.split();

        // Channels.
        let (to_server_tx, to_server_rx) = mpsc::unbounded_channel::<String>();
        let (from_server_tx, from_server_rx) = mpsc::unbounded_channel::<SignalMessage>();
        let (control_tx, mut control_rx) = mpsc::unbounded_channel::<SignalPayload>();

        // WS reader task.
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
                            | SignalPayload::StandbyAssigned
                            | SignalPayload::CredentialIssued { .. }
                            | SignalPayload::DelegationIssued { .. }
                            | SignalPayload::Revoked { .. }
                            | SignalPayload::RoleChanged { .. }
                            | SignalPayload::PresentCredential { .. }
                            | SignalPayload::AuthChallenge { .. }
                            | SignalPayload::TemporaryAdmit
                            | SignalPayload::SpentInviteNonces { .. }
                            | SignalPayload::ChatMessage { .. } => {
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

        // Determine role.
        enum Role {
            Host { media_port: u16, signal_port: u16 },
            Client,
            End,
        }

        let role = match control_rx.recv().await {
            Some(SignalPayload::BecomeHost {
                media_port: mp,
                signal_port: sp,
            }) => {
                tracing::info!(
                    media_port = mp,
                    signal_port = sp,
                    "Session: Elected as host (BecomeHost)"
                );
                Role::Host {
                    media_port: mp,
                    signal_port: sp,
                }
            }
            Some(SignalPayload::SessionJoined) => {
                tracing::info!("Session: Joined existing session as client");
                Role::Client
            }
            Some(SignalPayload::StandbyAssigned) => {
                tracing::info!("Session: Joined as client, designated standby host");
                Role::Client
            }
            Some(SignalPayload::SessionEnded) => {
                tracing::warn!(
                    "Migration: SessionEnded received before role — no session available"
                );
                let _ = output.send(VoiceEvent::SessionEnded).await;
                Role::End
            }
            None => {
                tracing::warn!(
                    "Migration: Control channel closed before first message — WebSocket may have dropped"
                );
                Role::End
            }
            Some(unexpected) => {
                tracing::warn!(
                    msg = ?unexpected,
                    "Migration: Unexpected first message — expected BecomeHost, SessionJoined, or SessionEnded"
                );
                Role::End
            }
        };

        let outcome = match role {
            Role::Host {
                media_port,
                signal_port,
            } => {
                run_host_and_participate(
                    signal_url,
                    group_id,
                    channel_id,
                    name,
                    media_port,
                    signal_port,
                    no_e2ee,
                    audio_config,
                    room_hash,
                    identity_pk,
                    host_nonce_context,
                    beta_key,
                    running.clone(),
                    to_server_tx,
                    from_server_rx,
                    &mut control_rx,
                    cmd_rx,
                    output,
                )
                .await
            }
            Role::Client => {
                run_client_session(
                    no_e2ee,
                    audio_config,
                    identity_pk,
                    running.clone(),
                    to_server_tx,
                    from_server_rx,
                    &mut control_rx,
                    cmd_rx,
                    output,
                )
                .await
            }
            Role::End => {
                ws_read_task.abort();
                ws_write_task.abort();
                break;
            }
        };

        ws_read_task.abort();
        ws_write_task.abort();

        match outcome {
            Ok(SessionOutcome::HostChanged) => {
                tracing::info!("Migration: HostChanged — disconnecting and reconnecting in 1s");
                let _ = output
                    .send(VoiceEvent::HostChanged {
                        reason: "Host changed".into(),
                    })
                    .await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                tracing::info!("Migration: Reconnecting to /ws/session now");
                running.store(true, Ordering::Relaxed);
                continue;
            }
            Ok(SessionOutcome::SessionEnded) => {
                tracing::warn!("Migration: SessionEnded — leaving call");
                let _ = output.send(VoiceEvent::SessionEnded).await;
                break;
            }
            Ok(SessionOutcome::Shutdown) => {
                tracing::info!("Migration: Shutdown (user left session)");
                break;
            }
            Err(e) => {
                let _ = output
                    .send(VoiceEvent::Error {
                        message: format!("{}", e),
                    })
                    .await;
                break;
            }
        }
    }
}

enum SessionOutcome {
    HostChanged,
    SessionEnded,
    Shutdown,
}

// ─── Host mode ───────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn run_host_and_participate(
    signal_url: &str,
    group_id: &str,
    channel_id: &str,
    name: &str,
    media_port: u16,
    signal_port: u16,
    no_e2ee: bool,
    audio_config: &AudioConfig,
    room_hash: Option<&str>,
    identity_pk: Option<[u8; 32]>,
    host_nonce_context: Option<&HostNonceContext>,
    beta_key: Option<&str>,
    running: Arc<AtomicBool>,
    _to_server: mpsc::UnboundedSender<String>,
    _from_server: mpsc::UnboundedReceiver<SignalMessage>,
    control_rx: &mut mpsc::UnboundedReceiver<SignalPayload>,
    cmd_rx: &mut mpsc::UnboundedReceiver<VoiceCommand>,
    output: &mut futures::channel::mpsc::Sender<VoiceEvent>,
) -> Result<SessionOutcome> {
    // 1. Fetch TURN credentials from the signaling server (automatic, no manual config).
    let turn_creds = crate::api_client::fetch_turn_credentials(signal_url, beta_key).await;
    if let Some(ref creds) = turn_creds {
        tracing::info!(server = %creds.turn_server, "Auto-fetched TURN credentials from signaling server");
    } else {
        tracing::info!("No TURN credentials available — SFU will run without relay");
    }

    // 2. Start the SFU.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<u16>();
    let config = rip_sfu::SfuConfig {
        media_port,
        signal_port,
        host_ip: None,
        stun_server: audio_config.stun_server.clone(),
        turn_server: turn_creds.as_ref().map(|c| c.turn_server.clone()),
        turn_username: turn_creds.as_ref().map(|c| c.username.clone()),
        turn_password: turn_creds.as_ref().map(|c| c.password.clone()),
        ready_tx: Some(ready_tx),
    };
    let sfu_handle = tokio::spawn(async move { rip_sfu::run_sfu(config, shutdown_rx).await });

    // Wait up to 5 s for the SFU to confirm it bound successfully.
    // If the port was in use, ready_tx is dropped and ready_rx returns Err.
    let actual_signal_port = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .context("SFU startup timed out")?
        .context("SFU failed to start (signal port may already be in use)")?;

    // 3. Connect as /ws/host bridge.
    let ws_host_url = if let Some(hash) = room_hash {
        format!("{}/ws/host?room={}", signal_url, hash)
    } else {
        format!(
            "{}/ws/host?group={}&channel={}",
            signal_url, group_id, channel_id
        )
    };
    let ws_host_req =
        ws_request_with_beta_key(&ws_host_url, beta_key).context("Bad host WS URL")?;
    let (ws_host_stream, _) = tokio_tungstenite::connect_async(ws_host_req)
        .await
        .context("Failed to connect as host")?;
    let (mut ws_host_sink, mut ws_host_source) = ws_host_stream.split();

    let local_sfu_addr = format!("127.0.0.1:{}", actual_signal_port);
    let (ws_out_tx, mut ws_out_rx) = mpsc::unbounded_channel::<String>();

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

    let mut client_tasks: HashMap<u32, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut client_bridges: HashMap<u32, mpsc::UnboundedSender<String>> = HashMap::new();

    // 4. Host participates via direct local TCP.
    let local_stream = tokio::net::TcpStream::connect(&local_sfu_addr)
        .await
        .context("Failed to connect to local SFU")?;
    let (local_read, local_write) = local_stream.into_split();
    let mut local_reader = tokio::io::BufReader::new(local_read);
    let mut local_writer = local_write;

    signaling::write_message(
        &mut local_writer,
        &SignalMessage::Join {
            name: name.to_string(),
        },
    )
    .await?;

    let (local_to_sfu_tx, mut local_to_sfu_rx) = mpsc::unbounded_channel::<String>();
    let (local_from_sfu_tx, local_from_sfu_rx) = mpsc::unbounded_channel::<SignalMessage>();
    let (key_store_tx, mut key_store_rx) = mpsc::unbounded_channel::<Arc<Mutex<KeyStore>>>();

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

    // Run client audio in a dedicated std::thread (AudioCapture is not Send).
    let client_running = running.clone();
    let _client_name = name.to_string();
    let (client_done_tx, mut client_done_rx) = tokio::sync::oneshot::channel::<Result<()>>();
    // We need an event sender for the client thread.
    let (inner_event_tx, mut inner_event_rx) = mpsc::unbounded_channel::<VoiceEvent>();
    let (device_change_tx, device_change_rx) = mpsc::unbounded_channel::<AudioDeviceChange>();
    let mute_flag = Arc::new(AtomicBool::new(true));
    let deafen_flag = Arc::new(AtomicBool::new(false));
    let input_vol_flag = Arc::new(AtomicU32::new(audio_config.input_volume.to_bits()));
    let output_vol_flag = Arc::new(AtomicU32::new(audio_config.output_volume.to_bits()));
    let vad_gate_flag = Arc::new(AtomicBool::new(audio_config.vad_gate_enabled));
    let vad_sensitivity_flag = Arc::new(AtomicU32::new(audio_config.vad_sensitivity.to_bits()));
    let echo_cancellation_flag = Arc::new(AtomicBool::new(audio_config.echo_cancellation));
    let speaker_safe_flag = Arc::new(AtomicBool::new(audio_config.speaker_safe_mode));
    let noise_suppression_flag = Arc::new(AtomicU32::new(
        audio_config.noise_suppression_amount.to_bits(),
    ));
    let user_volumes: Arc<Mutex<HashMap<u32, f32>>> = Arc::new(Mutex::new(HashMap::new()));
    let mf = mute_flag.clone();
    let df = deafen_flag.clone();
    let ivf = input_vol_flag.clone();
    let ovf = output_vol_flag.clone();
    let vgf = vad_gate_flag.clone();
    let vsf = vad_sensitivity_flag.clone();
    let ecf = echo_cancellation_flag.clone();
    let ssf = speaker_safe_flag.clone();
    let nsf = noise_suppression_flag.clone();
    let uvf = user_volumes.clone();
    let ac_input = audio_config.input_device.clone();
    let ac_output = audio_config.output_device.clone();

    let client_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(run_client_audio(
            no_e2ee,
            ac_input,
            ac_output,
            None,
            identity_pk,
            client_running,
            local_to_sfu_tx,
            local_from_sfu_rx,
            inner_event_tx,
            mf,
            df,
            ivf,
            ovf,
            vgf,
            vsf,
            ecf,
            ssf,
            nsf,
            uvf,
            device_change_rx,
            Some(key_store_tx),
        ));
        let _ = client_done_tx.send(result);
    });

    let mut outcome = SessionOutcome::Shutdown;
    let mut key_store: Option<Arc<Mutex<KeyStore>>> = None;
    let b64 = base64::engine::general_purpose::STANDARD;

    // 5. Main loop: host bridge + control + gui commands.
    loop {
        if !running.load(Ordering::Relaxed) {
            break;
        }

        tokio::select! {
            msg = ws_host_source.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<ServerToHost>(&text) {
                            Ok(ServerToHost::ClientJoined { conn_id, name: cname }) => {
                                let addr = local_sfu_addr.clone();
                                let (bridge_tx, mut bridge_rx) = mpsc::unbounded_channel::<String>();
                                let (resp_tx, mut resp_rx) = mpsc::unbounded_channel::<String>();
                                let task = tokio::spawn(async move {
                                    let Ok(stream) = tokio::net::TcpStream::connect(&addr).await else { return; };
                                    let (rh, mut wh) = stream.into_split();
                                    let mut rdr = tokio::io::BufReader::new(rh);
                                    let join_msg = SignalMessage::Join { name: cname };
                                    if signaling::write_message(&mut wh, &join_msg).await.is_err() { return; }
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
                                                    if signaling::write_message(&mut wh, &m).await.is_err() { break; }
                                                }
                                            }
                                        }
                                    }
                                });
                                client_tasks.insert(conn_id, task);
                                client_bridges.insert(conn_id, bridge_tx);
                                let ws_tx2 = ws_out_tx.clone();
                                let cid = conn_id;
                                tokio::spawn(async move {
                                    while let Some(json) = resp_rx.recv().await {
                                        if let Ok(p) = serde_json::from_str::<SignalPayload>(&json) {
                                            let hm = HostToServer::ToClient { conn_id: cid, msg: p };
                                            let _ = ws_tx2.send(serde_json::to_string(&hm).unwrap());
                                        }
                                    }
                                });
                            }
                            Ok(ServerToHost::FromClient { conn_id, msg }) => {
                                if is_identity_payload(&msg) {
                                    if let SignalPayload::PresentCredential { ref credential, sender_id, ref delegation } = msg {
                                        let _ = output.send(VoiceEvent::PeerCredentialPresented {
                                            credential: credential.clone(),
                                            sender_id,
                                            delegation: delegation.clone(),
                                        }).await;
                                    }

                                    // Second-gate: check PresentInvite nonces before forwarding.
                                    if let SignalPayload::PresentInvite { ref token, .. } = msg {
                                        if let Some(ctx) = host_nonce_context {
                                            if !check_and_record_nonce(ctx, token.nonce, token.expires_at).await {
                                                tracing::warn!(
                                                    conn_id,
                                                    "Rejected replayed invite nonce (host second gate)"
                                                );
                                                // Send error back to this connection only — do not forward.
                                                let err = SignalPayload::AuthChallenge {
                                                    nonce: "invite already used".to_string(),
                                                };
                                                let hm = HostToServer::ToClient { conn_id, msg: err };
                                                let _ = ws_out_tx.send(serde_json::to_string(&hm).unwrap());
                                                continue; // `select!` branch — skip forward
                                            }
                                        }
                                    }

                                    let relay = HostToServer::Broadcast {
                                        exclude: Some(conn_id),
                                        msg,
                                    };
                                    let _ = ws_out_tx.send(serde_json::to_string(&relay).unwrap());
                                } else if let Some(bt) = client_bridges.get(&conn_id) {
                                    let _ = bt.send(serde_json::to_string(&msg).unwrap());
                                }
                            }
                            Ok(ServerToHost::ClientLeft { conn_id }) => {
                                client_bridges.remove(&conn_id);
                                if let Some(t) = client_tasks.remove(&conn_id) { t.abort(); }
                            }
                            Ok(ServerToHost::Ping) => {
                                let pong = serde_json::to_string(&HostToServer::Pong).unwrap();
                                let _ = ws_host_sink.send(WsMessage::Text(pong.into())).await;
                            }
                            Err(_) => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => { break; }
                    _ => {}
                }
            }
            Some(json) = ws_out_rx.recv() => {
                if ws_host_sink.send(WsMessage::Text(json.into())).await.is_err() { break; }
            }
            ctrl = control_rx.recv() => {
                match ctrl {
                    Some(SignalPayload::HostChanged { reason }) => {
                        tracing::info!(
                            %reason,
                            "Migration: Host received HostChanged — we were host, disconnecting to reconnect"
                        );
                        // Hand off spent nonce list to the incoming new host before
                        // disconnecting so it inherits the second-gate state.
                        if let Some(ctx) = host_nonce_context {
                            let nonces = ctx.spent_nonces.lock().await.clone();
                            if !nonces.is_empty() {
                                let handoff = HostToServer::Broadcast {
                                    exclude: None,
                                    msg: SignalPayload::SpentInviteNonces { nonces },
                                };
                                let _ = ws_out_tx.send(serde_json::to_string(&handoff).unwrap());
                            }
                        }
                        outcome = SessionOutcome::HostChanged;
                        break;
                    }
                    Some(SignalPayload::SessionEnded) => {
                        tracing::warn!("Migration: Host received SessionEnded — session ended");
                        outcome = SessionOutcome::SessionEnded;
                        break;
                    }
                    Some(SignalPayload::CredentialIssued { credential, delegation }) => {
                        let _ = output.send(VoiceEvent::CredentialReceived { credential, delegation }).await;
                    }
                    Some(SignalPayload::DelegationIssued { delegation }) => {
                        let _ = output.send(VoiceEvent::DelegationReceived { delegation }).await;
                    }
                    Some(SignalPayload::Revoked { notice }) => {
                        let _ = output.send(VoiceEvent::Revoked { notice }).await;
                    }
                    Some(SignalPayload::RoleChanged { assignment }) => {
                        let _ = output.send(VoiceEvent::RoleChanged { assignment }).await;
                    }
                    Some(SignalPayload::PresentCredential { credential, sender_id, delegation }) => {
                        let _ = output.send(VoiceEvent::PeerCredentialPresented { credential, sender_id, delegation }).await;
                    }
                    Some(SignalPayload::SpentInviteNonces { nonces }) => {
                        // A prior host handed off its spent-nonce list. Merge into ours.
                        if let Some(ctx) = host_nonce_context {
                            merge_spent_nonces(ctx, nonces).await;
                        }
                    }
                    Some(SignalPayload::ChatMessage { id, name, timestamp, text, ciphertext, image_data, image_ciphertext }) => {
                        let emit = decrypt_chat_message(
                            no_e2ee,
                            key_store.as_ref(),
                            &b64,
                            id, name.as_str(), timestamp,
                            &text, &ciphertext, &image_data, &image_ciphertext,
                        );
                        if let Some(p) = emit {
                            let _ = output.send(VoiceEvent::SignalPayload(p)).await;
                        }
                    }
                    _ => {}
                }
            }
            key_store_opt = key_store_rx.recv() => {
                if let Some(ks) = key_store_opt {
                    key_store = Some(ks);
                }
            }
            // Forward inner events to GUI, fixing is_host for host context.
            Some(evt) = inner_event_rx.recv() => {
                let evt = match evt {
                    VoiceEvent::Connected { my_id, .. } => {
                        VoiceEvent::Connected { my_id, is_host: true }
                    }
                    other => other,
                };
                let _ = output.send(evt).await;
            }
            // GUI commands.
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    VoiceCommand::LeaveSession => { outcome = SessionOutcome::Shutdown; break; }
                    VoiceCommand::SetMuted(m) => { mute_flag.store(m, Ordering::Relaxed); }
                    VoiceCommand::SetDeafened(d) => { deafen_flag.store(d, Ordering::Relaxed); }
                    VoiceCommand::SetInputVolume(v) => { input_vol_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetOutputVolume(v) => { output_vol_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetInputDevice(d) => { let _ = device_change_tx.send(AudioDeviceChange::Input(d)); }
                    VoiceCommand::SetOutputDevice(d) => { let _ = device_change_tx.send(AudioDeviceChange::Output(d)); }
                    VoiceCommand::SetVadGate(g) => { vad_gate_flag.store(g, Ordering::Relaxed); }
                    VoiceCommand::SetVadSensitivity(v) => { vad_sensitivity_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetEchoCancellation(enabled) => { echo_cancellation_flag.store(enabled, Ordering::Relaxed); }
                    VoiceCommand::SetSpeakerSafeMode(enabled) => { speaker_safe_flag.store(enabled, Ordering::Relaxed); }
                    VoiceCommand::SetNoiseSuppressionAmount(amount) => { noise_suppression_flag.store(amount.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetUserVolume { id, volume } => {
                        if let Ok(mut m) = user_volumes.lock() { m.insert(id, volume); }
                    }
                    VoiceCommand::SendSignalPayload(json) => {
                        if let Ok(payload) = serde_json::from_str::<SignalPayload>(&json) {
                            let msg = encrypt_chat_payload(&payload, no_e2ee, key_store.as_ref(), &b64);
                            let broadcast = HostToServer::Broadcast { exclude: None, msg };
                            let _ = ws_out_tx.send(serde_json::to_string(&broadcast).unwrap());
                        }
                    }
                    _ => {}
                }
            }
            result = &mut client_done_rx => {
                if let Ok(Err(e)) = result { tracing::error!(%e, "Host audio error"); }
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

// ─── Client mode ─────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn run_client_session(
    no_e2ee: bool,
    audio_config: &AudioConfig,
    identity_pk: Option<[u8; 32]>,
    running: Arc<AtomicBool>,
    to_server: mpsc::UnboundedSender<String>,
    from_server: mpsc::UnboundedReceiver<SignalMessage>,
    control_rx: &mut mpsc::UnboundedReceiver<SignalPayload>,
    cmd_rx: &mut mpsc::UnboundedReceiver<VoiceCommand>,
    output: &mut futures::channel::mpsc::Sender<VoiceEvent>,
) -> Result<SessionOutcome> {
    let mute_flag = Arc::new(AtomicBool::new(true));
    let deafen_flag = Arc::new(AtomicBool::new(false));
    let input_vol_flag = Arc::new(AtomicU32::new(audio_config.input_volume.to_bits()));
    let output_vol_flag = Arc::new(AtomicU32::new(audio_config.output_volume.to_bits()));
    let vad_gate_flag = Arc::new(AtomicBool::new(audio_config.vad_gate_enabled));
    let vad_sensitivity_flag = Arc::new(AtomicU32::new(audio_config.vad_sensitivity.to_bits()));
    let echo_cancellation_flag = Arc::new(AtomicBool::new(audio_config.echo_cancellation));
    let speaker_safe_flag = Arc::new(AtomicBool::new(audio_config.speaker_safe_mode));
    let noise_suppression_flag = Arc::new(AtomicU32::new(
        audio_config.noise_suppression_amount.to_bits(),
    ));
    let user_volumes: Arc<Mutex<HashMap<u32, f32>>> = Arc::new(Mutex::new(HashMap::new()));

    let (inner_event_tx, mut inner_event_rx) = mpsc::unbounded_channel::<VoiceEvent>();
    let (_inner_ctrl_tx, mut _inner_ctrl_rx) = mpsc::unbounded_channel::<SignalPayload>();
    let (device_change_tx, device_change_rx) = mpsc::unbounded_channel::<AudioDeviceChange>();
    let (key_store_tx, mut key_store_rx) = mpsc::unbounded_channel::<Arc<Mutex<KeyStore>>>();

    let mf = mute_flag.clone();
    let df = deafen_flag.clone();
    let ivf = input_vol_flag.clone();
    let ovf = output_vol_flag.clone();
    let vgf = vad_gate_flag.clone();
    let vsf = vad_sensitivity_flag.clone();
    let ecf = echo_cancellation_flag.clone();
    let ssf = speaker_safe_flag.clone();
    let nsf = noise_suppression_flag.clone();
    let uvf = user_volumes.clone();
    let ac_input = audio_config.input_device.clone();
    let ac_output = audio_config.output_device.clone();
    let ac_stun = audio_config.stun_server.clone();

    let client_running = running.clone();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<Result<()>>();
    let signal_send = to_server.clone();

    let client_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(run_client_audio(
            no_e2ee,
            ac_input,
            ac_output,
            ac_stun,
            identity_pk,
            client_running,
            to_server,
            from_server,
            inner_event_tx,
            mf,
            df,
            ivf,
            ovf,
            vgf,
            vsf,
            ecf,
            ssf,
            nsf,
            uvf,
            device_change_rx,
            Some(key_store_tx),
        ));
        let _ = done_tx.send(result);
    });

    let mut outcome = SessionOutcome::Shutdown;
    let mut key_store: Option<Arc<Mutex<KeyStore>>> = None;
    let b64 = base64::engine::general_purpose::STANDARD;

    loop {
        tokio::select! {
            key_store_opt = key_store_rx.recv() => {
                if let Some(ks) = key_store_opt {
                    key_store = Some(ks);
                }
            }
            ctrl = control_rx.recv() => {
                match ctrl {
                    Some(SignalPayload::HostChanged { reason }) => {
                        tracing::info!(
                            %reason,
                            "Migration: Client received HostChanged — disconnecting to reconnect"
                        );
                        outcome = SessionOutcome::HostChanged;
                        break;
                    }
                    Some(SignalPayload::BecomeHost { media_port, signal_port }) => {
                        tracing::info!(
                            media_port, signal_port,
                            "Migration: Client received BecomeHost (promoted to new host) — disconnecting to reconnect"
                        );
                        outcome = SessionOutcome::HostChanged;
                        break;
                    }
                    Some(SignalPayload::SessionEnded) => {
                        tracing::warn!("Migration: Client received SessionEnded — leaving call");
                        outcome = SessionOutcome::SessionEnded;
                        break;
                    }
                    Some(SignalPayload::CredentialIssued { credential, delegation }) => {
                        let _ = output.send(VoiceEvent::CredentialReceived { credential, delegation }).await;
                    }
                    Some(SignalPayload::DelegationIssued { delegation }) => {
                        let _ = output.send(VoiceEvent::DelegationReceived { delegation }).await;
                    }
                    Some(SignalPayload::Revoked { notice }) => {
                        let _ = output.send(VoiceEvent::Revoked { notice }).await;
                    }
                    Some(SignalPayload::RoleChanged { assignment }) => {
                        let _ = output.send(VoiceEvent::RoleChanged { assignment }).await;
                    }
                    Some(SignalPayload::PresentCredential { credential, sender_id, delegation }) => {
                        let _ = output.send(VoiceEvent::PeerCredentialPresented { credential, sender_id, delegation }).await;
                    }
                    Some(SignalPayload::ChatMessage { id, name, timestamp, text, ciphertext, image_data, image_ciphertext }) => {
                        let emit = decrypt_chat_message(
                            no_e2ee,
                            key_store.as_ref(),
                            &b64,
                            id, name.as_str(), timestamp,
                            &text, &ciphertext, &image_data, &image_ciphertext,
                        );
                        if let Some(p) = emit {
                            let _ = output.send(VoiceEvent::SignalPayload(p)).await;
                        }
                    }
                    _ => {}
                }
            }
            Some(evt) = inner_event_rx.recv() => {
                let _ = output.send(evt).await;
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    VoiceCommand::LeaveSession => { outcome = SessionOutcome::Shutdown; break; }
                    VoiceCommand::SetMuted(m) => { mute_flag.store(m, Ordering::Relaxed); }
                    VoiceCommand::SetDeafened(d) => { deafen_flag.store(d, Ordering::Relaxed); }
                    VoiceCommand::SetInputVolume(v) => { input_vol_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetOutputVolume(v) => { output_vol_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetInputDevice(d) => { let _ = device_change_tx.send(AudioDeviceChange::Input(d)); }
                    VoiceCommand::SetOutputDevice(d) => { let _ = device_change_tx.send(AudioDeviceChange::Output(d)); }
                    VoiceCommand::SetVadGate(g) => { vad_gate_flag.store(g, Ordering::Relaxed); }
                    VoiceCommand::SetVadSensitivity(v) => { vad_sensitivity_flag.store(v.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetEchoCancellation(enabled) => { echo_cancellation_flag.store(enabled, Ordering::Relaxed); }
                    VoiceCommand::SetSpeakerSafeMode(enabled) => { speaker_safe_flag.store(enabled, Ordering::Relaxed); }
                    VoiceCommand::SetNoiseSuppressionAmount(amount) => { noise_suppression_flag.store(amount.to_bits(), Ordering::Relaxed); }
                    VoiceCommand::SetUserVolume { id, volume } => {
                        if let Ok(mut m) = user_volumes.lock() { m.insert(id, volume); }
                    }
                    VoiceCommand::SendSignalPayload(json) => {
                        if let Ok(payload) = serde_json::from_str::<SignalPayload>(&json) {
                            let to_send = encrypt_chat_payload(&payload, no_e2ee, key_store.as_ref(), &b64);
                            let _ = signal_send.send(serde_json::to_string(&to_send).unwrap());
                        }
                    }
                    _ => {}
                }
            }
            result = &mut done_rx => {
                if let Ok(Err(e)) = result { tracing::error!(%e, "Client audio error") }
                break;
            }
        }
    }

    running.store(false, Ordering::Relaxed);
    let _ = client_thread.join();
    Ok(outcome)
}

// ─── Core audio client (runs in std::thread) ────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn run_client_audio(
    no_e2ee: bool,
    input_device: Option<String>,
    output_device: Option<String>,
    stun_server: Option<String>,
    identity_pk: Option<[u8; 32]>,
    running: Arc<AtomicBool>,
    to_server: mpsc::UnboundedSender<String>,
    mut from_server: mpsc::UnboundedReceiver<SignalMessage>,
    event_tx: mpsc::UnboundedSender<VoiceEvent>,
    mute_flag: Arc<AtomicBool>,
    deafen_flag: Arc<AtomicBool>,
    input_vol_flag: Arc<AtomicU32>,
    output_vol_flag: Arc<AtomicU32>,
    vad_gate_flag: Arc<AtomicBool>,
    vad_sensitivity_flag: Arc<AtomicU32>,
    echo_cancellation_flag: Arc<AtomicBool>,
    speaker_safe_flag: Arc<AtomicBool>,
    noise_suppression_flag: Arc<AtomicU32>,
    user_volumes: Arc<Mutex<HashMap<u32, f32>>>,
    mut device_change_rx: mpsc::UnboundedReceiver<AudioDeviceChange>,
    key_store_tx: Option<mpsc::UnboundedSender<Arc<Mutex<KeyStore>>>>,
) -> Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let e2ee_enabled = !no_e2ee;

    let send_payload = |payload: &SignalPayload| {
        let json = serde_json::to_string(payload).unwrap();
        let _ = to_server.send(json);
    };

    // Read Welcome.
    let welcome = from_server
        .recv()
        .await
        .context("Connection closed before Welcome")?;
    let my_id = match welcome {
        SignalMessage::Welcome { id } => id,
        _ => bail!("Expected Welcome, got {:?}", welcome),
    };
    let _ = event_tx.send(VoiceEvent::Connected {
        my_id,
        is_host: false,
    });

    // Read SDP offer.
    let offer_msg = from_server
        .recv()
        .await
        .context("Connection closed before Offer")?;
    let offer_b64 = match offer_msg {
        SignalMessage::Offer { sdp } => sdp,
        _ => bail!("Expected Offer, got {:?}", offer_msg),
    };

    let offer_json = b64.decode(&offer_b64).context("Invalid offer base64")?;
    let offer = serde_json::from_slice(&offer_json).context("Invalid offer JSON")?;

    let mut rtc = Rtc::new(Instant::now());
    let local_ip = detect_local_ip()?;
    let udp_socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    let udp_local = udp_socket.local_addr()?;
    let candidate_addr: SocketAddr = (local_ip, udp_local.port()).into();
    rtc.add_local_candidate(Candidate::host(candidate_addr, "udp")?);

    // Discover public (srflx) address via STUN for NAT traversal.
    if let Some(ref stun_str) = stun_server {
        match resolve_host(stun_str).await {
            Ok(stun_addr) => {
                match rip_transport::stun::gather_srflx(&udp_socket, stun_addr).await {
                    Ok(srflx) => {
                        tracing::info!(%srflx, "Client STUN: discovered public address");
                        if let Ok(c) = Candidate::server_reflexive(srflx, candidate_addr, "udp") {
                            rtc.add_local_candidate(c);
                        }
                    }
                    Err(e) => tracing::warn!(%e, "Client STUN gathering failed"),
                }
            }
            Err(e) => tracing::warn!(%e, "Failed to resolve STUN server"),
        }
    }

    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .context("Failed to accept SDP offer")?;
    let answer_json = serde_json::to_vec(&answer)?;
    let answer_b64 = b64.encode(&answer_json);
    send_payload(&SignalPayload::Answer { sdp: answer_b64 });

    // Audio I/O — ring buffer halves are wrapped in Arc<Mutex<>> so we can
    // recreate capture/playback streams on device changes without losing the
    // buffers the encoding/mixing loop reads from.
    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (capture_prod, mut capture_cons) = capture_rb.split();
    let capture_prod = Arc::new(Mutex::new(capture_prod));

    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 40);
    let (mut playback_prod, playback_cons) = playback_rb.split();
    let playback_cons = Arc::new(Mutex::new(playback_cons));
    // Pre-fill playback buffer so the first callback has data before the main
    // loop runs; avoids startup underrun when no remote audio is yet available.
    {
        let silence = [0.0f32; FRAME_SIZE];
        for _ in 0..4 {
            if !push_playback_frame(&mut playback_prod, &silence) {
                break;
            }
        }
    }

    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        vad_sensitivity: f32::from_bits(vad_sensitivity_flag.load(Ordering::Relaxed)),
        echo_cancellation: echo_cancellation_flag.load(Ordering::Relaxed),
        noise_suppression_amount: f32::from_bits(noise_suppression_flag.load(Ordering::Relaxed)),
        ..VoicePipelineConfig::default()
    });
    let aec_ref_buf = rip_audio::dsp::new_shared_ref_buffer();
    let mut dsp_ref_frame = vec![0.0f32; FRAME_SIZE];
    // Helpers to (re)create audio streams — each call clones the shared
    // ring-buffer halves and atomic flags into fresh closures.
    let make_capture = |device: Option<&str>| -> Result<AudioCapture> {
        let cp = capture_prod.clone();
        let ivf = input_vol_flag.clone();
        AudioCapture::start(device, move |samples| {
            if let Ok(mut prod) = cp.try_lock() {
                let vol = f32::from_bits(ivf.load(Ordering::Relaxed));
                if vol >= 0.999 {
                    prod.push_slice(samples);
                } else {
                    let scaled: Vec<f32> = samples.iter().map(|&s| s * vol).collect();
                    prod.push_slice(&scaled);
                }
            }
        })
    };

    let underrun_log_last = Arc::new(Mutex::new(Instant::now()));
    let make_playback = |device: Option<&str>| -> Result<AudioPlayback> {
        let pc = playback_cons.clone();
        let df = deafen_flag.clone();
        let ovf = output_vol_flag.clone();
        let aec_ref = aec_ref_buf.clone();
        let underrun_log = underrun_log_last.clone();
        let mut last_sample: f32 = 0.0;
        let mut in_underrun = false;
        AudioPlayback::start(device, move |buf| {
            if let Ok(mut cons) = pc.try_lock() {
                if df.load(Ordering::Relaxed) {
                    // Drain the playback buffer while deafened so it doesn't
                    // accumulate. Otherwise undeafen would play a backlog burst.
                    let _ = cons.pop_slice(buf);
                    buf.fill(0.0);
                    last_sample = 0.0;
                    in_underrun = false;
                } else {
                    let read = cons.pop_slice(buf);
                    if read < buf.len() {
                        if let Ok(mut last) = underrun_log.lock() {
                            if last.elapsed() >= Duration::from_secs(2) {
                                tracing::warn!(
                                    read,
                                    requested = buf.len(),
                                    occupied = cons.occupied_len(),
                                    "Playback buffer underrun — not enough decoded audio"
                                );
                                *last = Instant::now();
                            }
                        }
                        // Underrun: crossfade from the last played sample to
                        // silence instead of a hard cut, avoiding clicks/pops.
                        if read > 0 {
                            last_sample = buf[read - 1];
                        }
                        let remaining = buf.len() - read;
                        let fade_len = remaining.min(64);
                        for i in 0..fade_len {
                            let t = (i + 1) as f32 / (fade_len + 1) as f32;
                            buf[read + i] = last_sample * (1.0 - t);
                        }
                        for s in &mut buf[read + fade_len..] {
                            *s = 0.0;
                        }
                        in_underrun = true;
                    } else {
                        if in_underrun {
                            // Fade in after an underrun to avoid a pop at the
                            // silence-to-audio transition.
                            let fade_len = buf.len().min(64);
                            for (i, sample) in buf.iter_mut().take(fade_len).enumerate() {
                                *sample *= (i + 1) as f32 / (fade_len + 1) as f32;
                            }
                            in_underrun = false;
                        }
                        if !buf.is_empty() {
                            last_sample = buf[buf.len() - 1];
                        }
                    }
                    let vol = f32::from_bits(ovf.load(Ordering::Relaxed));
                    if vol < 0.999 {
                        for s in buf.iter_mut() {
                            *s *= vol;
                        }
                    }
                }
            } else {
                for s in buf.iter_mut() {
                    *s = 0.0;
                }
            }
            // Feed playback audio to the AEC reference buffer.
            if let Ok(mut rb) = aec_ref.try_lock() {
                rb.write(buf);
            }
        })
    };

    let mut current_input_device = input_device;
    let mut current_output_device = output_device;
    let mut _capture: Option<AudioCapture> = match make_capture(current_input_device.as_deref()) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(%e, "Failed to open audio capture — joining without microphone");
            let _ = event_tx.send(VoiceEvent::Error {
                message: format!("Microphone unavailable: {}", e),
            });
            None
        }
    };
    let mut _playback: Option<AudioPlayback> = match make_playback(current_output_device.as_deref())
    {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(%e, "Failed to open audio playback — joining without speaker");
            let _ = event_tx.send(VoiceEvent::Error {
                message: format!("Speaker unavailable: {}", e),
            });
            None
        }
    };

    // Codec.
    let mut encoder = OpusEncoder::new()?;
    let mut pcm_in = vec![0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];
    let mut decoders: HashMap<str0m::media::Mid, OpusDecoder> = HashMap::new();
    let mut source_buffers: HashMap<str0m::media::Mid, VecDeque<f32>> = HashMap::new();
    let mut source_started: HashMap<str0m::media::Mid, bool> = HashMap::new();
    let mut pcm_out = vec![0f32; FRAME_SIZE];
    let mut playback_dsp = PlaybackProcessor::new();

    // Per-user volume: map receive Mids to participant IDs so we can
    // apply individual volume multipliers during the mixing step.
    // Built lazily by correlating ParticipantJoined with MediaData.
    // Audio may arrive before the join message (different transport
    // latencies), so we queue both sides and drain on match.
    let mut mid_to_user: HashMap<str0m::media::Mid, u32> = HashMap::new();
    let mut unmapped_users: VecDeque<u32> = VecDeque::new();
    let mut unmapped_mids: VecDeque<str0m::media::Mid> = VecDeque::new();

    // E2EE.
    let identity = if e2ee_enabled {
        Some(Identity::generate())
    } else {
        None
    };
    let key_store = if e2ee_enabled {
        let ks = KeyStore::new(my_id);
        let shared = Arc::new(Mutex::new(ks));
        if let Some(ref tx) = key_store_tx {
            let _ = tx.send(shared.clone());
        }
        Some(shared)
    } else {
        None
    };
    let mut peer_dh_keys: HashMap<u32, [u8; 32]> = HashMap::new();
    let mut peer_signing_keys: HashMap<u32, [u8; 32]> = HashMap::new();

    if let Some(ref id) = identity {
        let sig = id.sign_key_announce();
        send_payload(&SignalPayload::KeyAnnounce {
            id: my_id,
            dh_public: b64.encode(id.dh_public_bytes()),
            signing_public: b64.encode(id.signing_public_bytes()),
            signature: Some(b64.encode(sig)),
            identity_public: identity_pk.map(|pk| b64.encode(pk)),
        });
    }

    let mut decrypt_failures: u64 = 0;
    let mut send_mid: Option<str0m::media::Mid> = None;
    let mut out_media_numer: u64 = 0;
    let mut connected = false;
    let mut frames_sent: u64 = 0;
    let mut frames_recv: u64 = 0;
    let mut next_stats = Instant::now() + Duration::from_secs(5);
    let mut udp_buf = vec![0u8; 2000];

    // Speaking telemetry state.
    const VAD_REPORT_INTERVAL: Duration = Duration::from_millis(100);
    let mut vad_last_report = Instant::now();
    let mut vad_last_level: f32 = 0.0;

    // Buffer diagnostics: rate-limited logging to avoid spam.
    let mut ref_underrun_last = Instant::now();
    let mut playback_near_full_last = Instant::now();

    // Main audio loop.
    loop {
        if !running.load(Ordering::Relaxed) || !rtc.is_alive() {
            break;
        }

        // Send captured audio.
        if connected {
            if let Some(mid) = send_mid {
                let is_muted = mute_flag.load(Ordering::Relaxed);
                let vad_gate = vad_gate_flag.load(Ordering::Relaxed);
                pipeline.update_vad_sensitivity(f32::from_bits(
                    vad_sensitivity_flag.load(Ordering::Relaxed),
                ));
                pipeline.update_echo_cancellation(echo_cancellation_flag.load(Ordering::Relaxed));
                pipeline.update_speaker_safe_mode(speaker_safe_flag.load(Ordering::Relaxed));
                pipeline.update_noise_suppression_amount(f32::from_bits(
                    noise_suppression_flag.load(Ordering::Relaxed),
                ));

                // When muted, drain the capture buffer without encoding
                // or sending any packets. Report silence level to the UI.
                if is_muted {
                    while capture_cons.occupied_len() >= FRAME_SIZE {
                        capture_cons.pop_slice(&mut pcm_in);
                    }
                    pipeline.clear_pending_audio();
                    let now_vad = Instant::now();
                    if vad_last_level != 0.0
                        || now_vad.duration_since(vad_last_report) >= VAD_REPORT_INTERVAL
                    {
                        vad_last_level = 0.0;
                        vad_last_report = now_vad;
                        send_payload(&SignalPayload::Speaking {
                            id: my_id,
                            level: 0.0,
                        });
                        let _ = event_tx.send(VoiceEvent::SpeakingChanged {
                            id: my_id,
                            level: 0.0,
                        });
                    }
                } else {
                    while capture_cons.occupied_len() >= FRAME_SIZE {
                        let read = capture_cons.pop_slice(&mut pcm_in);
                        debug_assert_eq!(read, FRAME_SIZE);

                        // Feed playback reference into the voice pipeline so AEC
                        // can suppress remote audio leaking back into the mic.
                        if let Ok(mut rb) = aec_ref_buf.try_lock() {
                            let n = rb.read(&mut dsp_ref_frame);
                            if n < FRAME_SIZE
                                && ref_underrun_last.elapsed() >= Duration::from_secs(2)
                            {
                                tracing::warn!(
                                    read = n,
                                    expected = FRAME_SIZE,
                                    "AEC reference buffer underrun — playback lagging capture"
                                );
                                ref_underrun_last = Instant::now();
                            }
                        } else {
                            dsp_ref_frame.fill(0.0);
                        }
                        pipeline.feed_playback_reference(&dsp_ref_frame);

                        let speech_state = pipeline.process_capture_frame(&pcm_in, vad_gate);
                        let level = speech_state.level;
                        let now_vad = Instant::now();
                        if level != vad_last_level
                            || now_vad.duration_since(vad_last_report) >= VAD_REPORT_INTERVAL
                        {
                            vad_last_level = level;
                            vad_last_report = now_vad;
                            send_payload(&SignalPayload::Speaking { id: my_id, level });
                            let _ = event_tx.send(VoiceEvent::SpeakingChanged { id: my_id, level });
                        }

                        while pipeline.pop_transmit_frame(&mut pcm_in) {
                            if !pcm_in.iter().all(|s| s.is_finite()) {
                                pipeline.clear_pending_audio();
                                pipeline.reset_aec();
                                continue;
                            }
                            let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;
                            let payload: Vec<u8> = if let Some(ref ks) = key_store {
                                ks.lock().unwrap().encrypt(&opus_buf[..encoded_len])
                            } else {
                                opus_buf[..encoded_len].to_vec()
                            };

                            if let Some(writer) = rtc.writer(mid) {
                                let pt_and_rate = writer
                                    .payload_params()
                                    .next()
                                    .map(|p| (p.pt(), p.spec().clock_rate));
                                if let Some((pt, clock_rate)) = pt_and_rate {
                                    let media_time = MediaTime::new(out_media_numer, clock_rate);
                                    writer.write(pt, Instant::now(), media_time, payload).ok();
                                    out_media_numer += FRAME_SIZE as u64;
                                    frames_sent += 1;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            while capture_cons.occupied_len() >= FRAME_SIZE {
                capture_cons.pop_slice(&mut pcm_in);
            }
        }

        // Advance str0m's internal timers before polling for outputs.
        // Without this, the jitter buffer and RTCP scheduler stall when
        // the select! loop is dominated by UDP recv (both directions active).
        let _ = rtc.handle_input(Input::Timeout(Instant::now()));

        // Drain Rtc outputs.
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
                    Event::IceConnectionStateChange(state) => match state {
                        IceConnectionState::Connected | IceConnectionState::Completed => {
                            if !connected {
                                connected = true;
                            }
                        }
                        IceConnectionState::Disconnected => {
                            connected = false;
                        }
                        _ => {}
                    },
                    Event::MediaAdded(media) => {
                        if media.kind == MediaKind::Audio && media.direction.is_sending() {
                            send_mid = Some(media.mid);
                        }
                    }
                    Event::MediaData(data) => {
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            mid_to_user.entry(data.mid)
                        {
                            if let Some(uid) = unmapped_users.pop_front() {
                                e.insert(uid);
                            } else if !unmapped_mids.contains(&data.mid) {
                                unmapped_mids.push_back(data.mid);
                            }
                        }
                        let opus_data: Option<Vec<u8>> = if let Some(ref ks) = key_store {
                            match ks.lock().unwrap().decrypt(&data.data) {
                                Ok(pt) => Some(pt),
                                Err(_) => {
                                    decrypt_failures += 1;
                                    None
                                }
                            }
                        } else {
                            Some(data.data.to_vec())
                        };
                        if let Some(opus_payload) = opus_data {
                            let decoder = decoders
                                .entry(data.mid)
                                .or_insert_with(|| OpusDecoder::new().unwrap());

                            // FEC recovery: when packets were lost, try to reconstruct
                            // the previous frame from FEC data in the current packet.
                            if !data.contiguous {
                                if let Ok(FRAME_SIZE) =
                                    decoder.decode_fec(&opus_payload, &mut pcm_out)
                                {
                                    if decoded_frame_valid(&pcm_out) {
                                        let buf = source_buffers.entry(data.mid).or_default();
                                        buf.extend(&pcm_out[..FRAME_SIZE]);
                                    }
                                }
                            }

                            if let Ok(samples) = decoder.decode(&opus_payload, &mut pcm_out) {
                                if samples != FRAME_SIZE {
                                    tracing::warn!(
                                        mid = ?data.mid,
                                        decoded_samples = samples,
                                        "Dropping decoded audio with unexpected frame size"
                                    );
                                    continue;
                                }
                                if !decoded_frame_valid(&pcm_out) {
                                    decoders.remove(&data.mid);
                                    continue;
                                }
                                let buf = source_buffers.entry(data.mid).or_default();
                                buf.extend(&pcm_out[..FRAME_SIZE]);
                                const MAX_SOURCE_BUF: usize = FRAME_SIZE * 10;
                                if buf.len() > MAX_SOURCE_BUF {
                                    buf.drain(..FRAME_SIZE);
                                }
                                frames_recv += 1;
                            }
                        }
                    }
                    _ => {}
                },
                Err(_) => break Instant::now(),
            }
        };

        // Mix decoded audio into the playback ring buffer.
        // New sources are held back until PREBUFFER_SAMPLES have accumulated
        // (120 ms) to absorb network jitter before starting playout. Once
        // started, we require >1 frame so we keep a cushion and avoid
        // draining to zero (underrun before the next packet). If it drains
        // completely (e.g. long silence), it re-prebuffers.
        //
        // The loop is capped at MIX_AHEAD_CAP (~160 ms) of buffered audio
        // to prevent multi-sender packet bursts from flooding the ring
        // faster than the hardware callback can drain it.
        {
            const PREBUFFER_SAMPLES: usize = FRAME_SIZE * 6;
            let uv = user_volumes.lock().ok();
            let mut mixed = [0.0f32; FRAME_SIZE];
            loop {
                // Once started, require >1 frame so we keep a cushion and avoid
                // draining to zero (which causes underrun before the next packet).
                let active_sources: Vec<(str0m::media::Mid, f32)> = source_buffers
                    .iter()
                    .filter(|(mid, buf)| {
                        let started = source_started.get(mid).copied().unwrap_or(false);
                        if started {
                            buf.len() > FRAME_SIZE
                        } else {
                            buf.len() >= PREBUFFER_SAMPLES
                        }
                    })
                    .map(|(mid, _)| {
                        (
                            *mid,
                            participant_playback_volume(mid, &mid_to_user, uv.as_deref()),
                        )
                    })
                    .collect();
                if active_sources.is_empty() {
                    // Feed silence when no remote audio to prevent playback underrun.
                    // Device callbacks often request ~500 samples (~10 ms). Keep 4 frames
                    // to absorb jitter; push multiple frames per iteration to fill quickly.
                    const IDLE_SILENCE_THRESHOLD: usize = FRAME_SIZE * 36; // push when < 4 frames
                    let silence = [0.0f32; FRAME_SIZE];
                    while playback_prod.vacant_len() > IDLE_SILENCE_THRESHOLD {
                        if !push_playback_frame(&mut playback_prod, &silence) {
                            break;
                        }
                    }
                    break;
                }
                for (mid, _) in &active_sources {
                    source_started.insert(*mid, true);
                }
                // Throttle: stop pushing when the ring already holds ≥160 ms
                // of audio. Prevents flooding from multi-sender packet bursts;
                // excess stays in source_buffers and drains on later iterations.
                const MIX_AHEAD_CAP: usize = FRAME_SIZE * 8;
                if playback_prod.vacant_len() + MIX_AHEAD_CAP <= FRAME_SIZE * 40 {
                    break;
                }
                // Drift compensation: when 2+ sources are active, drop frames from any source
                // that is more than one frame ahead of the minimum. This prevents clock drift
                // between independent capture devices from causing phase misalignment (screeching)
                // during sustained dual transmission.
                if active_sources.len() >= 2 {
                    let min_len = active_sources
                        .iter()
                        .filter_map(|(mid, _)| source_buffers.get(mid).map(|b| b.len()))
                        .min()
                        .unwrap_or(0);
                    for (mid, _) in &active_sources {
                        let buf = source_buffers.get_mut(mid).unwrap();
                        while buf.len() > min_len.saturating_add(FRAME_SIZE) {
                            buf.drain(..FRAME_SIZE);
                        }
                    }
                }
                let mix_gain = overlap_mix_gain(active_sources.iter().map(|(_, vol)| *vol).sum());
                mixed.fill(0.0);
                for (mid, vol) in &active_sources {
                    let buf = source_buffers.get_mut(mid).unwrap();
                    for (i, sample) in buf.drain(..FRAME_SIZE).enumerate() {
                        mixed[i] += sample * vol * mix_gain;
                    }
                }
                for s in &mut mixed {
                    *s = soft_limit(*s);
                }
                playback_dsp.process(&mut mixed);
                let vacant = playback_prod.vacant_len();
                if (FRAME_SIZE..FRAME_SIZE * 3).contains(&vacant)
                    && playback_near_full_last.elapsed() >= Duration::from_secs(2)
                {
                    tracing::warn!(
                        vacant,
                        capacity = FRAME_SIZE * 40,
                        "Playback buffer near full — may drop frames soon"
                    );
                    playback_near_full_last = Instant::now();
                }
                if !push_playback_frame(&mut playback_prod, &mixed) {
                    tracing::warn!("Dropping playback frame because the output ring is full");
                }
            }
            // Note: source_started stays true once set — re-prebuffering
            // after brief network gaps caused periodic 60ms silence holes
            // that manifest as buzzing. Cleanup happens on ParticipantLeft.
        }

        // Stats.
        let now = Instant::now();
        if now >= next_stats {
            next_stats = now + Duration::from_secs(5);
            let peers = key_store
                .as_ref()
                .map(|ks| ks.lock().unwrap().peer_count())
                .unwrap_or(0);
            let _ = event_tx.send(VoiceEvent::StatsUpdate {
                frames_sent,
                frames_recv,
                e2ee_peers: peers,
                decrypt_failures,
            });
        }

        // Wait for input. Use 3 ms min sleep so the mix loop runs often enough
        // to keep the playback buffer fed when receiving (callback ~10 ms).
        let duration = if timeout > now {
            timeout.duration_since(now).min(Duration::from_millis(3))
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
                        let _ = rtc.handle_input(input);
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
                        if let SignalMessage::ParticipantJoined { id, .. } = &signal_msg {
                            if let Some(mid) = unmapped_mids.pop_front() {
                                mid_to_user.insert(mid, *id);
                            } else {
                                unmapped_users.push_back(*id);
                            }
                        }
                        if let SignalMessage::ParticipantLeft { id } = &signal_msg {
                            let stale_mids: Vec<_> = mid_to_user
                                .iter()
                                .filter(|(_, uid)| **uid == *id)
                                .map(|(mid, _)| *mid)
                                .collect();
                            mid_to_user.retain(|_, uid| *uid != *id);
                            unmapped_users.retain(|uid| *uid != *id);
                            for mid in stale_mids {
                                source_buffers.remove(&mid);
                                source_started.remove(&mid);
                                decoders.remove(&mid);
                            }
                        }
                        handle_signaling_msg(
                            &signal_msg, my_id, &identity, identity_pk,
                            &key_store, &mut peer_dh_keys, &mut peer_signing_keys,
                            &to_server, &b64, &event_tx,
                        );
                    }
                    None => break,
                }
            }
            _ = tokio::time::sleep(duration) => {
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
        }

        // Drain any remaining queued UDP packets so that packets from
        // multiple sources arriving close together are all fed to the
        // Rtc before the next poll_output + mix cycle.
        loop {
            match udp_socket.try_recv_from(&mut udp_buf) {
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
                    let _ = rtc.handle_input(input);
                }
                Err(_) => break,
            }
        }

        // Handle audio device changes (hot-swap mid-call).
        while let Ok(change) = device_change_rx.try_recv() {
            match change {
                AudioDeviceChange::Input(dev) => {
                    tracing::info!(device = ?dev, "Switching input device");
                    _capture = None;
                    current_input_device = dev;
                    _capture = match make_capture(current_input_device.as_deref()) {
                        Ok(c) => Some(c),
                        Err(e) => {
                            tracing::error!(%e, "Failed to open new input device");
                            match make_capture(None) {
                                Ok(c) => Some(c),
                                Err(e2) => {
                                    tracing::error!(%e2, "Failed to open default input device — mic disabled");
                                    None
                                }
                            }
                        }
                    };
                }
                AudioDeviceChange::Output(dev) => {
                    tracing::info!(device = ?dev, "Switching output device");
                    _playback = None;
                    current_output_device = dev;
                    _playback = match make_playback(current_output_device.as_deref()) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            tracing::error!(%e, "Failed to open new output device");
                            match make_playback(None) {
                                Ok(p) => Some(p),
                                Err(e2) => {
                                    tracing::error!(%e2, "Failed to open default output device — speaker disabled");
                                    None
                                }
                            }
                        }
                    };
                }
            }
        }
    }

    Ok(())
}

// ─── Signaling message handler ───────────────────────────────────────────────

fn handle_signaling_msg(
    msg: &SignalMessage,
    my_id: u32,
    identity: &Option<Identity>,
    identity_pk: Option<[u8; 32]>,
    key_store: &Option<Arc<Mutex<KeyStore>>>,
    peer_dh_keys: &mut HashMap<u32, [u8; 32]>,
    peer_signing_keys: &mut HashMap<u32, [u8; 32]>,
    to_server: &mpsc::UnboundedSender<String>,
    b64: &base64::engine::GeneralPurpose,
    event_tx: &mpsc::UnboundedSender<VoiceEvent>,
) {
    let send = |payload: &SignalPayload| {
        let _ = to_server.send(serde_json::to_string(payload).unwrap());
    };

    match msg {
        SignalMessage::ParticipantJoined { id, name } => {
            let _ = event_tx.send(VoiceEvent::ParticipantJoined {
                id: *id,
                name: name.clone(),
            });
            if let Some(ref my_identity) = identity {
                let sig = my_identity.sign_key_announce();
                send(&SignalPayload::KeyAnnounce {
                    id: my_id,
                    dh_public: b64.encode(my_identity.dh_public_bytes()),
                    signing_public: b64.encode(my_identity.signing_public_bytes()),
                    signature: Some(b64.encode(sig)),
                    identity_public: identity_pk.map(|pk| b64.encode(pk)),
                });
            }
        }
        SignalMessage::ParticipantLeft { id } => {
            let _ = event_tx.send(VoiceEvent::ParticipantLeft { id: *id });
            peer_dh_keys.remove(id);
            peer_signing_keys.remove(id);
            if let Some(ref ks) = key_store {
                let mut guard = ks.lock().unwrap();
                guard.remove_peer(*id);
                guard.rotate();
                send(&SignalPayload::KeyRotated {
                    id: my_id,
                    epoch: guard.my_epoch(),
                });
                if let Some(ref my_identity) = identity {
                    for (&peer_id, peer_dh_pub) in peer_dh_keys.iter() {
                        let shared = my_identity.dh_shared_secret(peer_dh_pub);
                        let wrapped =
                            KeyStore::wrap_key(guard.my_sender_key(), guard.my_epoch(), &shared);
                        send(&SignalPayload::SenderKey {
                            from_id: my_id,
                            to_id: peer_id,
                            epoch: guard.my_epoch(),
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
            identity_public,
        } => {
            if *peer_id == my_id {
                return;
            }

            // Decode keys.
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

            // Verify signature (MITM protection).
            if let Some(sig_b64) = signature {
                let Ok(sig_bytes) = b64.decode(sig_b64) else {
                    tracing::warn!(peer_id, "KeyAnnounce invalid signature encoding — rejected");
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
                        "KeyAnnounce SIGNATURE FAILED — possible MITM! Rejecting key."
                    );
                    return;
                }
                tracing::info!(peer_id, "KeyAnnounce signature verified");
            } else {
                tracing::error!(peer_id, "KeyAnnounce unsigned — rejecting (possible MITM)");
                return;
            }

            // Decode optional persistent identity key.
            let peer_identity_pk: Option<[u8; 32]> = identity_public.as_deref().and_then(|s| {
                let bytes = b64.decode(s).ok()?;
                if bytes.len() == 32 {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    Some(arr)
                } else {
                    None
                }
            });

            // TOFU: warn on identity key change.
            if let Some(known) = peer_signing_keys.get(peer_id) {
                if *known != sign_pub {
                    tracing::error!(peer_id, "IDENTITY KEY CHANGED for peer {}!", peer_id);
                }
            }
            peer_signing_keys.insert(*peer_id, sign_pub);
            let _ = event_tx.send(VoiceEvent::PeerIdentityVerified {
                id: *peer_id,
                signing_pk: sign_pub,
                identity_pk: peer_identity_pk,
            });

            peer_dh_keys.insert(*peer_id, dh_pub);
            if let (Some(ref my_identity), Some(ks)) = (identity, key_store.as_ref()) {
                let guard = ks.lock().unwrap();
                let shared = my_identity.dh_shared_secret(&dh_pub);
                let wrapped = KeyStore::wrap_key(guard.my_sender_key(), guard.my_epoch(), &shared);
                send(&SignalPayload::SenderKey {
                    from_id: my_id,
                    to_id: *peer_id,
                    epoch: guard.my_epoch(),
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
            let Some(ref ks) = key_store else {
                return;
            };
            let Some(peer_dh_pub) = peer_dh_keys.get(from_id) else {
                return;
            };
            let Ok(wrapped_bytes) = b64.decode(wrapped_key) else {
                return;
            };
            let shared = my_identity.dh_shared_secret(peer_dh_pub);
            match KeyStore::unwrap_key(&wrapped_bytes, *epoch, &shared) {
                Ok(sender_key) => {
                    ks.lock()
                        .unwrap()
                        .add_peer_key(*from_id, *epoch, sender_key);
                }
                Err(e) => tracing::warn!(from_id, %e, "Failed to unwrap sender key"),
            }
        }
        SignalMessage::ActiveSpeakers { ref speakers } => {
            let _ = event_tx.send(VoiceEvent::ActiveSpeakersUpdated {
                speakers: speakers.clone(),
            });
        }
        SignalMessage::Speaking { id, level } => {
            let _ = event_tx.send(VoiceEvent::SpeakingChanged {
                id: *id,
                level: *level,
            });
        }
        _ => {}
    }
}

// ─── Protocol conversion helpers ─────────────────────────────────────────────

fn signal_to_payload(msg: &SignalMessage) -> SignalPayload {
    let json = serde_json::to_string(msg).unwrap();
    serde_json::from_str(&json).unwrap()
}

fn payload_to_signal(payload: &SignalPayload) -> SignalMessage {
    let json = serde_json::to_string(payload).unwrap();
    serde_json::from_str(&json).unwrap_or_else(|e| {
        tracing::warn!(%e, "Unrecognised SignalPayload variant — dropping");
        SignalMessage::ParticipantLeft { id: u32::MAX }
    })
}

/// Decrypt incoming ChatMessage (text and/or image) when E2EE is on.
/// Returns Some(decrypted payload) to emit to GUI, or None to drop.
fn decrypt_chat_message(
    no_e2ee: bool,
    key_store: Option<&Arc<Mutex<KeyStore>>>,
    b64: &base64::engine::GeneralPurpose,
    id: u32,
    name: &str,
    timestamp: u64,
    text: &Option<String>,
    ciphertext: &Option<String>,
    image_data: &Option<String>,
    image_ciphertext: &Option<String>,
) -> Option<SignalPayload> {
    let decrypt_text = |ct: &str| -> Option<String> {
        if no_e2ee {
            return None;
        }
        let ks = key_store?;
        let enc = b64.decode(ct).ok()?;
        let guard = ks.lock().ok()?;
        let pt = guard.decrypt(&enc).ok()?;
        String::from_utf8(pt).ok()
    };
    let decrypt_image = |ict: &str| -> Option<String> {
        if no_e2ee {
            return None;
        }
        let ks = key_store?;
        let enc = b64.decode(ict).ok()?;
        let guard = ks.lock().ok()?;
        let pt = guard.decrypt(&enc).ok()?;
        Some(b64.encode(&pt))
    };

    if let Some(ref ct) = ciphertext {
        if let Some(t) = decrypt_text(ct) {
            let img = image_ciphertext
                .as_ref()
                .and_then(|ict| decrypt_image(ict))
                .or_else(|| image_data.clone());
            return Some(SignalPayload::ChatMessage {
                id,
                name: name.to_string(),
                timestamp,
                text: Some(t),
                ciphertext: None,
                image_data: img,
                image_ciphertext: None,
            });
        }
        return None;
    }
    if let Some(ref ict) = image_ciphertext {
        if let Some(img) = decrypt_image(ict) {
            return Some(SignalPayload::ChatMessage {
                id,
                name: name.to_string(),
                timestamp,
                text: text.clone(),
                ciphertext: None,
                image_data: Some(img),
                image_ciphertext: None,
            });
        }
        return None;
    }
    if text.is_some() || image_data.is_some() {
        Some(SignalPayload::ChatMessage {
            id,
            name: name.to_string(),
            timestamp,
            text: text.clone(),
            ciphertext: None,
            image_data: image_data.clone(),
            image_ciphertext: None,
        })
    } else {
        None
    }
}

/// Encrypt outgoing ChatMessage (text and/or image) when E2EE is on.
fn encrypt_chat_payload(
    payload: &SignalPayload,
    no_e2ee: bool,
    key_store: Option<&Arc<Mutex<KeyStore>>>,
    b64: &base64::engine::GeneralPurpose,
) -> SignalPayload {
    let SignalPayload::ChatMessage {
        id,
        name,
        timestamp,
        text,
        ciphertext,
        image_data,
        image_ciphertext,
    } = payload
    else {
        return payload.clone();
    };
    if no_e2ee || key_store.is_none() {
        return payload.clone();
    }
    let mut out_text = text.clone();
    let mut out_ciphertext = ciphertext.clone();
    let mut out_image_data = image_data.clone();
    let mut out_image_ciphertext = image_ciphertext.clone();

    if let Some(t) = text {
        if let Ok(mut enc) = key_store.unwrap().lock() {
            let ct = enc.encrypt(t.as_bytes());
            out_text = None;
            out_ciphertext = Some(b64.encode(&ct));
        }
    }
    if let Some(img_b64) = image_data {
        if let Ok(enc_bytes) = b64.decode(img_b64) {
            if let Ok(mut enc) = key_store.unwrap().lock() {
                let ct = enc.encrypt(&enc_bytes);
                out_image_data = None;
                out_image_ciphertext = Some(b64.encode(&ct));
            }
        }
    }

    SignalPayload::ChatMessage {
        id: *id,
        name: name.clone(),
        timestamp: *timestamp,
        text: out_text,
        ciphertext: out_ciphertext,
        image_data: out_image_data,
        image_ciphertext: out_image_ciphertext,
    }
}

/// Returns `true` for identity/credential payloads that the SFU doesn't
/// understand and must be relayed directly between peers.
fn is_identity_payload(p: &SignalPayload) -> bool {
    matches!(
        p,
        SignalPayload::PresentCredential { .. }
            | SignalPayload::PresentInvite { .. }
            | SignalPayload::AuthChallenge { .. }
            | SignalPayload::AuthResponse { .. }
            | SignalPayload::CredentialRequest { .. }
            | SignalPayload::CredentialIssued { .. }
            | SignalPayload::DelegationIssued { .. }
            | SignalPayload::RoleChanged { .. }
            | SignalPayload::ChannelSync { .. }
            | SignalPayload::Revoked { .. }
            | SignalPayload::TemporaryAdmit
            | SignalPayload::SpentInviteNonces { .. }
            | SignalPayload::ChatMessage { .. }
    )
}

// ─── Host spent-nonce helpers ─────────────────────────────────────────────────

/// Check and record a PresentInvite nonce (host second gate).
///
/// Returns `true` if the nonce is fresh and was recorded, `false` if already seen.
/// On success, persists the updated list to disk so it survives crashes and is
/// available for migration handoff.
async fn check_and_record_nonce(ctx: &HostNonceContext, nonce: [u8; 8], expires_at: u64) -> bool {
    let mut guard = ctx.spent_nonces.lock().await;
    if guard.iter().any(|n| n.nonce == nonce) {
        return false;
    }
    guard.push(rip_identity::storage::SpentNonce { nonce, expires_at });
    let nonces_snapshot = guard.clone();
    drop(guard);

    // Persist asynchronously (best-effort; failure is non-fatal).
    persist_spent_nonces(&ctx.credentials_dir, ctx.group_pk, &nonces_snapshot);
    true
}

/// Merge an incoming nonce list (from migration handoff) into the local store.
async fn merge_spent_nonces(
    ctx: &HostNonceContext,
    incoming: Vec<rip_identity::storage::SpentNonce>,
) {
    if incoming.is_empty() {
        return;
    }
    let mut guard = ctx.spent_nonces.lock().await;
    for n in incoming {
        if !guard.iter().any(|e| e.nonce == n.nonce) {
            guard.push(n);
        }
    }
    let nonces_snapshot = guard.clone();
    drop(guard);
    persist_spent_nonces(&ctx.credentials_dir, ctx.group_pk, &nonces_snapshot);
}

/// Reload a group file, update `spent_invite_nonces`, and save back to disk.
/// Runs blocking I/O on the calling thread (called from async context after
/// releasing the nonce lock, so it doesn't hold any async mutex across await).
fn persist_spent_nonces(
    credentials_dir: &std::path::Path,
    group_pk: [u8; 32],
    nonces: &[rip_identity::storage::SpentNonce],
) {
    let filename = rip_identity::storage::group_filename(&group_pk);
    let path = credentials_dir.join(&filename);
    let json = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut data: rip_identity::storage::LocalGroupData = match serde_json::from_str(&json) {
        Ok(d) => d,
        Err(_) => return,
    };
    data.spent_invite_nonces = nonces.to_vec();
    let _ = rip_identity::storage::save_group_data(credentials_dir, &data);
}

/// Soft limiter: passes signals below the knee unchanged, then smoothly
/// compresses toward ±1.0 using a rational curve. Avoids the harsh harmonics
/// that hard clipping (`clamp`) produces when multiple speakers overlap.
#[inline]
fn participant_playback_volume(
    mid: &str0m::media::Mid,
    mid_to_user: &HashMap<str0m::media::Mid, u32>,
    user_volumes: Option<&HashMap<u32, f32>>,
) -> f32 {
    mid_to_user
        .get(mid)
        .and_then(|uid| user_volumes.and_then(|m| m.get(uid).copied()))
        .unwrap_or(1.0)
}

#[inline]
fn overlap_mix_gain(total_requested_gain: f32) -> f32 {
    if total_requested_gain > 1.0 {
        1.0 / total_requested_gain
    } else {
        1.0
    }
}

#[inline]
fn push_playback_frame<P>(playback_prod: &mut P, frame: &[f32; FRAME_SIZE]) -> bool
where
    P: Producer<Item = f32> + Observer,
{
    if playback_prod.vacant_len() < FRAME_SIZE {
        return false;
    }

    let written = playback_prod.push_slice(frame);
    debug_assert_eq!(written, FRAME_SIZE);
    written == FRAME_SIZE
}

fn decoded_frame_valid(pcm: &[f32]) -> bool {
    pcm[..FRAME_SIZE]
        .iter()
        .all(|s| s.is_finite() && s.abs() <= 2.0)
}

#[inline]
fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.7;
    const HEADROOM: f32 = 1.0 - KNEE; // 0.3
    let ax = x.abs();
    if ax <= KNEE {
        return x;
    }
    let excess = ax - KNEE;
    let compressed = KNEE + HEADROOM * excess / (excess + HEADROOM);
    x.signum() * compressed
}

/// Resolve a `host:port` string to a [`SocketAddr`], preferring IPv4.
async fn resolve_host(s: &str) -> anyhow::Result<SocketAddr> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_limit_identity_below_knee() {
        for &x in &[0.0, 0.1, -0.3, 0.5, 0.69, -0.7] {
            let y = soft_limit(x);
            assert!(
                (y - x).abs() < 1e-6,
                "Below knee: soft_limit({x}) = {y}, expected {x}"
            );
        }
    }

    #[test]
    fn soft_limit_stays_within_bounds() {
        for &x in &[1.0, 2.0, 5.0, 10.0, 100.0, -1.0, -3.0, -50.0] {
            let y = soft_limit(x);
            assert!(y.abs() <= 1.0, "soft_limit({x}) = {y}, exceeds ±1.0");
            assert_eq!(y.signum(), x.signum(), "sign preserved for {x}");
        }
    }

    #[test]
    fn overlap_mix_gain_preserves_single_speaker_level() {
        assert_eq!(overlap_mix_gain(0.5), 1.0);
        assert_eq!(overlap_mix_gain(1.0), 1.0);
    }

    #[test]
    fn overlap_mix_gain_averages_overlapping_speakers() {
        assert!((overlap_mix_gain(2.0) - 0.5).abs() < 1e-6);
        assert!((overlap_mix_gain(1.5) - (2.0 / 3.0)).abs() < 1e-6);
        assert!((overlap_mix_gain(3.0) - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn push_playback_frame_is_atomic() {
        let rb = HeapRb::<f32>::new(FRAME_SIZE * 2);
        let (mut prod, mut cons) = rb.split();
        let frame = [0.25_f32; FRAME_SIZE];
        let capacity = prod.vacant_len();
        assert!(capacity >= FRAME_SIZE);
        let filler_len = capacity - (FRAME_SIZE - 1);
        let filler = vec![0.0; filler_len];

        let pushed = prod.push_slice(&filler);
        assert_eq!(pushed, filler_len);
        assert!(
            !push_playback_frame(&mut prod, &frame),
            "frame push should fail when less than a full frame fits"
        );

        let mut drained = vec![0.0; filler_len];
        let read = cons.pop_slice(&mut drained);
        assert_eq!(read, filler_len);
        assert!(drained.iter().all(|&s| s.abs() < 1e-6));

        assert!(push_playback_frame(&mut prod, &frame));
        let mut out = vec![0.0; FRAME_SIZE];
        let read = cons.pop_slice(&mut out);
        assert_eq!(read, FRAME_SIZE);
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn normalized_overlap_stays_below_soft_limit_knee() {
        let a = 0.6_f32;
        let b = 0.6_f32;
        let normalized = (a + b) * overlap_mix_gain(2.0);
        assert!(
            (normalized - 0.6).abs() < 1e-6,
            "Expected overlap normalization to preserve average level, got {normalized}"
        );
        assert_eq!(soft_limit(normalized), normalized);

        let triple = (a + b + 0.6) * overlap_mix_gain(3.0);
        assert!(
            (triple - 0.6).abs() < 1e-6,
            "Expected three-speaker overlap to stay controlled, got {triple}"
        );
        assert_eq!(soft_limit(triple), triple);
    }

    #[test]
    fn soft_limit_monotonic() {
        let mut prev = soft_limit(0.0);
        for i in 1..200 {
            let x = i as f32 * 0.05;
            let y = soft_limit(x);
            assert!(y >= prev, "Not monotonic at {x}: {y} < {prev}");
            prev = y;
        }
    }

    #[test]
    fn mix_ahead_cap_throttles_ring() {
        const RING_CAP: usize = FRAME_SIZE * 40;
        const MIX_AHEAD_CAP: usize = FRAME_SIZE * 8;
        let rb = HeapRb::<f32>::new(RING_CAP);
        let (mut prod, mut cons) = rb.split();

        let frame = [0.1_f32; FRAME_SIZE];
        loop {
            let should_throttle = prod.vacant_len() + MIX_AHEAD_CAP <= RING_CAP;
            if should_throttle {
                break;
            }
            assert!(push_playback_frame(&mut prod, &frame));
        }
        let occupied = RING_CAP - prod.vacant_len();
        assert!(
            occupied >= MIX_AHEAD_CAP,
            "Ring should hold at least MIX_AHEAD_CAP samples, got {occupied}"
        );
        assert!(
            prod.vacant_len() >= FRAME_SIZE,
            "Ring must still have room — cap should fire before physical full"
        );

        // Draining one frame should re-open the throttle for exactly one push.
        let mut drain = vec![0.0; FRAME_SIZE];
        assert_eq!(cons.pop_slice(&mut drain), FRAME_SIZE);
        let reopened = prod.vacant_len() + MIX_AHEAD_CAP > RING_CAP;
        assert!(reopened, "Draining one frame should reopen the throttle");
        assert!(push_playback_frame(&mut prod, &frame));
    }
}
