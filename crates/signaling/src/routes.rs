//! REST API routes for group/channel directory management.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

use crate::protocol::{
    ChannelInfo, CreateChannelRequest, CreateGroupRequest, GroupInfo, SessionStatus,
};
use crate::state::AppState;

// ─── TURN credential vending ─────────────────────────────────────────────────

/// GET /api/turn-credentials — generate time-limited TURN credentials.
///
/// Reads `TURN_SECRET` and `TURN_SERVER` from environment variables.
/// Returns 404 if TURN is not configured on this server.
pub async fn turn_credentials() -> impl IntoResponse {
    let secret = match std::env::var("TURN_SECRET") {
        Ok(s) if !s.is_empty() => s,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "TURN not configured" })),
            );
        }
    };
    let server = match std::env::var("TURN_SERVER") {
        Ok(s) if !s.is_empty() => s,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "TURN server address not configured" })),
            );
        }
    };

    let lifetime_secs: u64 = 86400; // 24 hours
    let (username, password) = generate_turn_credentials(&secret, "rip-disc", lifetime_secs);

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "turn_server": server,
            "username": username,
            "password": password,
        })),
    )
}

/// Generate time-limited TURN credentials (coturn `--use-auth-secret` mode).
fn generate_turn_credentials(
    shared_secret: &str,
    name: &str,
    lifetime_secs: u64,
) -> (String, String) {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    use sha1::Sha1;

    let expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + lifetime_secs;

    let username = format!("{}:{}", expiry, name);

    let mut mac = Hmac::<Sha1>::new_from_slice(shared_secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(username.as_bytes());
    let result = mac.finalize().into_bytes();

    let password = base64::engine::general_purpose::STANDARD.encode(result);

    (username, password)
}

// ─── Directory routes ────────────────────────────────────────────────────────

/// POST /api/groups — create a group.
pub async fn create_group(
    State(state): State<AppState>,
    Json(req): Json<CreateGroupRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::new_v4().to_string()[..8].to_string();
    state.create_group(id.clone(), req.name.clone()).await;
    tracing::info!(id = %id, name = %req.name, "Group created");
    (
        StatusCode::CREATED,
        Json(serde_json::json!({ "id": id, "name": req.name })),
    )
}

/// GET /api/groups — list all groups.
pub async fn list_groups(State(state): State<AppState>) -> impl IntoResponse {
    let groups = state.list_groups().await;
    let result: Vec<serde_json::Value> = groups
        .into_iter()
        .map(|(id, name)| serde_json::json!({ "id": id, "name": name }))
        .collect();
    Json(result)
}

/// GET /api/groups/:id — get a group with its channels and session status.
pub async fn get_group(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
) -> impl IntoResponse {
    match state.get_group(&group_id).await {
        Some((id, name, channels)) => {
            let mut channel_infos = Vec::new();
            for (ch_id, ch_name) in channels {
                let status = state
                    .get_channel_status(&group_id, &ch_id)
                    .await
                    .unwrap_or(SessionStatus::Offline);
                let participants = state.get_channel_participants(&group_id, &ch_id).await;
                channel_infos.push(ChannelInfo {
                    id: ch_id,
                    name: ch_name,
                    status,
                    participants,
                });
            }
            let info = GroupInfo {
                id,
                name,
                channels: channel_infos,
            };
            (StatusCode::OK, Json(serde_json::to_value(info).unwrap()))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Group not found" })),
        ),
    }
}

/// POST /api/groups/:id/channels — create a channel in a group.
pub async fn create_channel(
    State(state): State<AppState>,
    Path(group_id): Path<String>,
    Json(req): Json<CreateChannelRequest>,
) -> impl IntoResponse {
    let ch_id = uuid::Uuid::new_v4().to_string()[..8].to_string();
    if state
        .create_channel(&group_id, ch_id.clone(), req.name.clone())
        .await
    {
        tracing::info!(group_id = %group_id, ch_id = %ch_id, name = %req.name, "Channel created");
        (
            StatusCode::CREATED,
            Json(serde_json::json!({ "id": ch_id, "name": req.name })),
        )
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Group not found" })),
        )
    }
}

// ─── Invite redemption ───────────────────────────────────────────────────────

/// Request body for `POST /api/invite/redeem`.
#[derive(Debug, serde::Deserialize)]
pub struct RedeemInviteRequest {
    pub token: rip_identity::invite::InviteToken,
}

/// POST /api/invite/redeem — validate an invite token, mark its nonce as spent,
/// and issue a short-lived (120s) session token the client uses to authenticate
/// the subsequent `/ws/session` connection.
///
/// Responses:
/// - 200 `{ "session_token": "<64 hex chars>" }` — token accepted.
/// - 400 `{ "error": "invalid or expired invite" }` — bad/expired token.
/// - 409 `{ "error": "invite already used" }` — nonce replay detected.
pub async fn redeem_invite(
    State(state): State<AppState>,
    Json(req): Json<RedeemInviteRequest>,
) -> impl IntoResponse {
    if let Err(e) = rip_identity::invite::verify_invite_signature_only(&req.token) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("invalid or expired invite: {e}") })),
        );
    }

    if !state
        .spend_nonce(req.token.nonce, req.token.expires_at)
        .await
    {
        tracing::warn!("Invite nonce replay detected");
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "invite already used" })),
        );
    }

    let session_token = state.issue_session_token().await;
    let hex_token: String = session_token.iter().map(|b| format!("{:02x}", b)).collect();

    tracing::info!("Invite redeemed, session token issued");
    (
        StatusCode::OK,
        Json(serde_json::json!({ "session_token": hex_token })),
    )
}

/// GET /api/groups/:group_id/channels/:ch_id — get channel details + status.
pub async fn get_channel(
    State(state): State<AppState>,
    Path((group_id, ch_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match state.get_channel_status(&group_id, &ch_id).await {
        Some(status) => {
            let participants = state.get_channel_participants(&group_id, &ch_id).await;
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "group_id": group_id,
                    "channel_id": ch_id,
                    "status": status,
                    "participants": participants,
                })),
            )
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Channel not found" })),
        ),
    }
}
