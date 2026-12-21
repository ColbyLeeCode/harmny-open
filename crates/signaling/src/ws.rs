//! WebSocket handlers for host, client, and session connections.

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::response::IntoResponse;
use futures::stream::StreamExt;
use futures::SinkExt;
use tokio::sync::mpsc;

use crate::protocol::{HostToServer, ServerToHost, SignalPayload};
use crate::state::AppState;

// ─── Query parameters ───────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
pub struct HostQuery {
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    /// Opaque room hash (decentralized mode). Takes precedence over group/channel.
    #[serde(default)]
    pub room: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ClientQuery {
    pub group: String,
    pub channel: String,
    pub name: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct SessionQuery {
    /// Legacy: group ID (used with `channel` to derive session key).
    #[serde(default)]
    pub group: Option<String>,
    /// Legacy: channel ID.
    #[serde(default)]
    pub channel: Option<String>,
    /// Legacy: display name.
    #[serde(default)]
    pub name: Option<String>,
    /// Opaque room hash (decentralized mode). Takes precedence over group/channel.
    #[serde(default)]
    pub room: Option<String>,
    /// Server token for authentication (decentralized mode).
    #[serde(default)]
    pub auth: Option<String>,
    /// Whether this participant is willing to host (default: true).
    #[serde(default = "default_true")]
    pub can_host: bool,
    /// Suggested media port (used if this participant becomes host).
    #[serde(default = "default_media_port")]
    pub media_port: u16,
    /// Suggested signal port (used if this participant becomes host).
    #[serde(default = "default_signal_port")]
    pub signal_port: u16,
}

fn default_true() -> bool {
    true
}
fn default_media_port() -> u16 {
    5000
}
fn default_signal_port() -> u16 {
    9000
}

/// Validate a connection's `auth` parameter.
///
/// Two accepted formats:
/// 1. **64 hex chars** (32-byte session token): issued by `POST /api/invite/redeem`.
///    Consumed on first use — single-use for new members joining via invite.
/// 2. **`SERVER_TOKEN` env var value**: used by existing credentialed members.
///    Falls back to "allow all" when the env var is unset or empty.
async fn validate_auth(state: &AppState, auth: Option<&str>) -> bool {
    if let Some(token_str) = auth {
        if token_str.len() == 64 && token_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Some(bytes) = decode_hex_32(token_str) {
                return state.consume_session_token(&bytes).await;
            }
            return false;
        }
    }
    // Fall back to static SERVER_TOKEN comparison (existing member flow).
    match std::env::var("SERVER_TOKEN") {
        Ok(expected) if !expected.is_empty() => auth.is_some_and(|token| token == expected),
        _ => true,
    }
}

/// Decode 64 lowercase hex chars into 32 bytes. Returns `None` on bad input.
fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in bytes.chunks(2).enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolve a session key from query params. Prefers `room` (opaque hash)
/// over legacy `group`/`channel` pair.
fn resolve_session_key(query: &SessionQuery) -> Option<(String, String)> {
    if let Some(ref room) = query.room {
        Some((room.clone(), room.clone()))
    } else {
        match (&query.group, &query.channel) {
            (Some(g), Some(c)) => Some((g.clone(), c.clone())),
            _ => None,
        }
    }
}

// ─── Host WebSocket ─────────────────────────────────────────────────────────

/// GET /ws/host?group=X&channel=Y — SFU host connects here.
/// Also accepts `room=HASH` which takes precedence (decentralized mode).
pub async fn ws_host(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<HostQuery>,
) -> impl IntoResponse {
    let (group_id, ch_id) = if let Some(ref room) = query.room {
        (room.clone(), room.clone())
    } else {
        (
            query.group.unwrap_or_default(),
            query.channel.unwrap_or_default(),
        )
    };
    ws.on_upgrade(move |socket| handle_host(socket, state, group_id, ch_id))
}

async fn handle_host(socket: WebSocket, state: AppState, group_id: String, ch_id: String) {
    let (mut ws_sink, mut ws_stream) = socket.split();

    // Channel for messages to send to the host.
    let (host_tx, mut host_rx) = mpsc::unbounded_channel::<String>();

    // A weak reference identifies this bridge without keeping its receiver open.
    let bridge = host_tx.downgrade();
    if !state.register_host(&group_id, &ch_id, host_tx).await {
        tracing::warn!(
            group_id = %group_id, ch_id = %ch_id,
            "Failed to register host (channel not found or session exists)"
        );
        let _ = ws_sink.send(Message::Close(None)).await;
        return;
    }

    tracing::info!(group_id = %group_id, ch_id = %ch_id, "Host connected");

    // Heartbeat: ping every 5 seconds.
    let hb_group = group_id.clone();
    let hb_ch = ch_id.clone();
    let hb_state = state.clone();
    let hb_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            interval.tick().await;
            hb_state.update_heartbeat(&hb_group, &hb_ch).await;
        }
    });

    // Main loop: relay between host WebSocket and internal channels.
    loop {
        tokio::select! {
            // Messages from host WebSocket.
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Err(e) = process_host_message(&state, &group_id, &ch_id, &text).await {
                            tracing::debug!(%e, "Bad host message");
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }

            // Messages to send to the host.
            outgoing = host_rx.recv() => {
                let Some(json) = outgoing else {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    break;
                };
                if ws_sink.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    hb_handle.abort();
    let Some(host_tx) = bridge.upgrade() else {
        return;
    };
    if state
        .remove_if_current_host(&group_id, &ch_id, &host_tx)
        .await
    {
        tracing::info!(group_id = %group_id, ch_id = %ch_id, "Host disconnected, session removed");
    } else {
        tracing::info!(group_id = %group_id, ch_id = %ch_id, "Host disconnected (session already cleaned up)");
    }
}

/// Process a message from the SFU host.
async fn process_host_message(
    state: &AppState,
    group_id: &str,
    ch_id: &str,
    text: &str,
) -> anyhow::Result<()> {
    let msg: HostToServer = serde_json::from_str(text)?;

    match msg {
        HostToServer::ToClient { conn_id, msg } => {
            state.send_to_client(group_id, ch_id, conn_id, &msg).await;
        }
        HostToServer::Broadcast { exclude, msg } => {
            state
                .broadcast_to_participants_excluding_conn(group_id, ch_id, exclude, &msg)
                .await;
        }
        HostToServer::Pong => {
            state.update_heartbeat(group_id, ch_id).await;
        }
    }

    Ok(())
}

// ─── Client WebSocket ───────────────────────────────────────────────────────

/// GET /ws/client?group=X&channel=Y&name=Z — voice client connects here.
pub async fn ws_client(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<ClientQuery>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| {
        handle_client(socket, state, query.group, query.channel, query.name)
    })
}

async fn handle_client(
    socket: WebSocket,
    state: AppState,
    group_id: String,
    ch_id: String,
    name: String,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();

    // Channel for messages to send to this client.
    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<String>();

    // Register with the session.
    let conn_id = match state
        .register_client(&group_id, &ch_id, None, client_tx)
        .await
    {
        Some(id) => id,
        None => {
            tracing::warn!(
                group_id = %group_id, ch_id = %ch_id,
                "No active session on channel"
            );
            let err = serde_json::json!({"type": "Error", "message": "No active session"});
            let _ = ws_sink.send(Message::Text(err.to_string().into())).await;
            let _ = ws_sink.send(Message::Close(None)).await;
            return;
        }
    };

    tracing::info!(
        group_id = %group_id, ch_id = %ch_id,
        conn_id, name = %name,
        "Client connected"
    );

    // Notify the host about the new client.
    let join_msg = ServerToHost::ClientJoined {
        conn_id,
        name: name.clone(),
    };
    if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
        let _ = host_tx.send(serde_json::to_string(&join_msg).unwrap());
    }

    // Main loop.
    loop {
        tokio::select! {
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        // Parse as SignalPayload and forward to host.
                        match serde_json::from_str::<SignalPayload>(&text) {
                            Ok(payload) => {
                                let relay = ServerToHost::FromClient {
                                    conn_id,
                                    msg: payload,
                                };
                                if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
                                    let _ = host_tx.send(serde_json::to_string(&relay).unwrap());
                                }
                            }
                            Err(e) => {
                                tracing::debug!(conn_id, %e, "Bad client message");
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }

            Some(json) = client_rx.recv() => {
                if ws_sink.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    }

    // Notify host about disconnect.
    let leave_msg = ServerToHost::ClientLeft { conn_id };
    if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
        let _ = host_tx.send(serde_json::to_string(&leave_msg).unwrap());
    }

    state.remove_client(&group_id, &ch_id, conn_id).await;
    tracing::info!(conn_id, "Client disconnected");
}

// ─── Session WebSocket (Phase 9 — unified host election) ────────────────────

/// GET /ws/session?group=X&channel=Y&name=Z&can_host=true — unified session participant.
///
/// If no active session exists and `can_host=true`, the server elects this
/// participant as host (sends `BecomeHost`). The client is expected to start
/// its SFU and connect back as `/ws/host`. Otherwise, the participant waits
/// for the host to register and then gets connected as a regular client.
pub async fn ws_session(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<SessionQuery>,
) -> std::result::Result<impl IntoResponse, (axum::http::StatusCode, &'static str)> {
    if !validate_auth(&state, query.auth.as_deref()).await {
        return Err((
            axum::http::StatusCode::UNAUTHORIZED,
            "invalid or missing server token",
        ));
    }

    let (group_id, ch_id) = resolve_session_key(&query).ok_or((
        axum::http::StatusCode::BAD_REQUEST,
        "missing room or group/channel params",
    ))?;

    let name = query.name.unwrap_or_default();

    Ok(ws.on_upgrade(move |socket| {
        handle_session(
            socket,
            state,
            group_id,
            ch_id,
            name,
            query.can_host,
            query.media_port,
            query.signal_port,
        )
    }))
}

async fn handle_session(
    socket: WebSocket,
    state: AppState,
    group_id: String,
    ch_id: String,
    name: String,
    can_host: bool,
    media_port: u16,
    signal_port: u16,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();

    // Channel for messages to send to this participant.
    let (participant_tx, mut participant_rx) = mpsc::unbounded_channel::<String>();

    // Register as a session participant.
    let my_id = state
        .add_participant(
            &group_id,
            &ch_id,
            name.clone(),
            can_host,
            participant_tx.clone(),
        )
        .await;

    tracing::info!(
        group_id = %group_id, ch_id = %ch_id,
        participant_id = my_id, name = %name, can_host,
        "Session participant connected"
    );

    // Track the session's conn_id (assigned when registering as client).
    let mut session_conn_id: Option<u32> = None;

    // Check if a session is already active, or if a host has been elected
    // but hasn't registered via /ws/host yet (the 500ms+ SFU startup window).
    let session_active = state.has_active_session(&group_id, &ch_id).await;
    let host_pending = !session_active && state.get_host_info(&group_id, &ch_id).await.is_some();

    if !session_active && !host_pending {
        // No active session, no pending host — try to elect a host.
        if can_host {
            tracing::info!(my_id, %name, "Elected as host (first participant)");

            // Mark this participant as host via elect_host (sets is_host=true).
            state.elect_host(&group_id, &ch_id).await;

            // Send BecomeHost to this participant.
            let become_host = SignalPayload::BecomeHost {
                media_port,
                signal_port,
            };
            let json = serde_json::to_string(&become_host).unwrap();
            if ws_sink.send(Message::Text(json.into())).await.is_err() {
                state.remove_participant(&group_id, &ch_id, my_id).await;
                return;
            }

            // Elect standby from remaining participants (now correctly excludes host).
            if let Some((standby_id, standby_name)) = state.elect_standby(&group_id, &ch_id).await {
                tracing::info!(standby_id, %standby_name, "Standby elected");
                state
                    .send_to_participant(
                        &group_id,
                        &ch_id,
                        standby_id,
                        &SignalPayload::StandbyAssigned,
                    )
                    .await;
            }
        } else {
            // Can't host, no session — send error and wait for host.
            let err = serde_json::json!({"type": "Error", "message": "No active session and cannot host"});
            let _ = ws_sink.send(Message::Text(err.to_string().into())).await;
        }
    } else {
        // Session is active, or a host is starting up (pending). If pending,
        // wait for the session to become active before registering as a client.
        if host_pending {
            tracing::info!(my_id, %name, "Waiting for pending host to register session");
            let mut became_active = false;
            for _ in 0..30 {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                if state.has_active_session(&group_id, &ch_id).await {
                    became_active = true;
                    break;
                }
                // If the pending host disappeared, stop waiting.
                if state.get_host_info(&group_id, &ch_id).await.is_none() {
                    break;
                }
            }
            if !became_active {
                // Pending host never registered — try to become host ourselves.
                if can_host {
                    tracing::warn!(my_id, %name, "Pending host timed out — electing self");
                    state.elect_host(&group_id, &ch_id).await;
                    let become_host = SignalPayload::BecomeHost {
                        media_port,
                        signal_port,
                    };
                    let json = serde_json::to_string(&become_host).unwrap();
                    if ws_sink.send(Message::Text(json.into())).await.is_err() {
                        state.remove_participant(&group_id, &ch_id, my_id).await;
                        return;
                    }
                } else {
                    let err = serde_json::json!({"type": "Error", "message": "No active session"});
                    let _ = ws_sink.send(Message::Text(err.to_string().into())).await;
                    state.remove_participant(&group_id, &ch_id, my_id).await;
                    return;
                }
                // Skip the client registration below.
            }
        }

        // If session is now active, join as a regular client.
        if state.has_active_session(&group_id, &ch_id).await {
            let joined_msg = SignalPayload::SessionJoined;
            let json = serde_json::to_string(&joined_msg).unwrap();
            if ws_sink.send(Message::Text(json.into())).await.is_err() {
                state.remove_participant(&group_id, &ch_id, my_id).await;
                return;
            }

            // Register as a client on the active session.
            let conn_id = state
                .register_client(&group_id, &ch_id, Some(my_id), participant_tx.clone())
                .await;

            if let Some(cid) = conn_id {
                session_conn_id = Some(cid);
                tracing::info!(my_id, conn_id = cid, %name, "Joining existing session as client");

                // Notify the host.
                let join_msg = ServerToHost::ClientJoined {
                    conn_id: cid,
                    name: name.clone(),
                };
                if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
                    let _ = host_tx.send(serde_json::to_string(&join_msg).unwrap());
                }

                // Elect standby if we're eligible and there's no standby yet.
                if can_host && state.get_standby_info(&group_id, &ch_id).await.is_none() {
                    if let Some((standby_id, _standby_name)) =
                        state.elect_standby(&group_id, &ch_id).await
                    {
                        if standby_id == my_id {
                            tracing::info!(my_id, "Designated as standby host");
                            let standby_msg = SignalPayload::StandbyAssigned;
                            let json = serde_json::to_string(&standby_msg).unwrap();
                            let _ = ws_sink.send(Message::Text(json.into())).await;
                        }
                    }
                }
            }
        }
    }

    // Keepalive: send a WebSocket Ping every 15 seconds to prevent
    // proxies (e.g. Heroku's 55-second idle timeout) from killing the
    // participant connection. The /ws/host endpoint has its own heartbeat,
    // but the /ws/session participant WS previously had none.
    let mut keepalive = tokio::time::interval(std::time::Duration::from_secs(15));
    keepalive.tick().await; // consume the immediate first tick

    // Main loop: relay messages between participant and the system.
    loop {
        tokio::select! {
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        // Parse as SignalPayload and forward to host.
                        match serde_json::from_str::<SignalPayload>(&text) {
                            Ok(payload) => {
                                // Forward to host via the session.
                                if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
                                    // Use the session's conn_id (not participant_id).
                                    let cid = session_conn_id.unwrap_or(my_id);
                                    let relay = ServerToHost::FromClient {
                                        conn_id: cid,
                                        msg: payload,
                                    };
                                    let _ = host_tx.send(serde_json::to_string(&relay).unwrap());
                                }
                            }
                            Err(e) => {
                                tracing::debug!(my_id, %e, "Bad session participant message");
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }

            Some(json) = participant_rx.recv() => {
                if ws_sink.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }

            _ = keepalive.tick() => {
                if ws_sink.send(Message::Ping(vec![].into())).await.is_err() {
                    break;
                }
            }
        }
    }

    // Clean up.
    tracing::info!(my_id, %name, "Session participant disconnected");

    let was_host = state
        .get_host_info(&group_id, &ch_id)
        .await
        .map(|(id, _)| id == my_id)
        .unwrap_or(false);

    // Remove from participants.
    state.remove_participant(&group_id, &ch_id, my_id).await;

    // If this was the host, trigger migration.
    if was_host {
        tracing::warn!(
            my_id,
            "Host participant disconnected — triggering migration"
        );
        // Remove the old session.
        state.remove_session(&group_id, &ch_id).await;

        // Find a host candidate WITHOUT marking them as host yet.
        // They will be properly elected when they reconnect via the
        // normal first-join flow. Using elect_host here would set
        // is_host=true, causing a cascade: the new host disconnects
        // to reconnect, the server sees another "host disconnect",
        // and triggers migration again — kicking everyone.
        if let Some((new_host_id, new_host_name)) =
            state.find_host_candidate(&group_id, &ch_id).await
        {
            tracing::info!(new_host_id, %new_host_name, "New host elected (migration)");

            // Tell the new host to become host. They will disconnect
            // and reconnect, at which point the normal host election
            // flow sets is_host=true properly.
            state
                .send_to_participant(
                    &group_id,
                    &ch_id,
                    new_host_id,
                    &SignalPayload::BecomeHost {
                        media_port,
                        signal_port,
                    },
                )
                .await;

            // Notify all remaining participants EXCEPT the new host
            // about the migration. They will also reconnect.
            state
                .broadcast_to_participants(
                    &group_id,
                    &ch_id,
                    Some(new_host_id),
                    &SignalPayload::HostChanged {
                        reason: "Host disconnected — reconnecting to new host".to_string(),
                    },
                )
                .await;

            // Standby election is skipped during migration — it will
            // be handled naturally when participants reconnect.
        } else {
            // No eligible host — end the session.
            tracing::warn!("No eligible host — session ended");
            state
                .broadcast_to_participants(&group_id, &ch_id, None, &SignalPayload::SessionEnded)
                .await;
        }
    } else {
        // Regular participant left — notify host using session conn_id.
        let cid = session_conn_id.unwrap_or(my_id);
        let leave_msg = ServerToHost::ClientLeft { conn_id: cid };
        if let Some(host_tx) = state.get_host_tx(&group_id, &ch_id).await {
            let _ = host_tx.send(serde_json::to_string(&leave_msg).unwrap());
        }
        state.remove_client(&group_id, &ch_id, cid).await;

        // Check if session is empty.
        if state.participant_count(&group_id, &ch_id).await == 0 {
            state.remove_session(&group_id, &ch_id).await;
            tracing::info!("Last participant left — session ended");
        }
    }
}
