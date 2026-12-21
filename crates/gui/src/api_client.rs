//! REST client for the signaling server directory API.

use anyhow::Result;
use rip_signaling::protocol::{ChannelInfo, GroupInfo, SessionStatus};
use serde::Deserialize;

/// Minimal group response from POST (no channels yet).
#[derive(Debug, Deserialize)]
struct CreateGroupResp {
    id: String,
    name: String,
}

/// Minimal channel response from POST.
#[derive(Debug, Deserialize)]
struct CreateChannelResp {
    id: String,
    name: String,
}

/// TURN credentials returned by the signaling server.
#[derive(Debug, Clone, Deserialize)]
pub struct TurnCredentials {
    pub turn_server: String,
    pub username: String,
    pub password: String,
}

/// Distinguishable API errors so the GUI can handle 401 specially.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("beta key required or invalid (401)")]
    BetaKeyRequired,
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

const BETA_KEY_HEADER: &str = "X-Beta-Key";

fn build_client(beta_key: Option<&str>) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(key) = beta_key {
        if let Ok(val) = reqwest::header::HeaderValue::from_str(key) {
            headers.insert(BETA_KEY_HEADER, val);
        }
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn check_beta_rejection(status: reqwest::StatusCode) -> Result<(), ApiError> {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(ApiError::BetaKeyRequired);
    }
    Ok(())
}

/// Fetch time-limited TURN credentials from the signaling server.
///
/// Returns `None` if TURN is not configured on the server (404) or if the
/// request fails for any reason. Callers should treat `None` as "no TURN
/// available" and continue without relay.
pub async fn fetch_turn_credentials(
    base_url: &str,
    beta_key: Option<&str>,
) -> Option<TurnCredentials> {
    let http_base = base_url
        .replace("wss://", "https://")
        .replace("ws://", "http://");
    let url = format!("{}/api/turn-credentials", http_base);
    let client = build_client(beta_key);
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => resp.json::<TurnCredentials>().await.ok(),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(%e, "Failed to fetch TURN credentials");
            None
        }
    }
}

/// Fetch the list of all groups (with their channels and status).
pub async fn list_groups(
    base_url: &str,
    beta_key: Option<&str>,
) -> Result<Vec<GroupInfo>, ApiError> {
    let url = format!("{}/api/groups", base_url);
    let client = build_client(beta_key);
    let resp = client.get(&url).send().await.map_err(anyhow::Error::from)?;
    check_beta_rejection(resp.status())?;

    let groups: Vec<CreateGroupResp> = resp.json().await.map_err(anyhow::Error::from)?;
    let mut result = Vec::new();
    for g in groups {
        match get_group(base_url, &g.id, beta_key).await {
            Ok(info) => result.push(info),
            Err(_) => {
                result.push(GroupInfo {
                    id: g.id,
                    name: g.name,
                    channels: Vec::new(),
                });
            }
        }
    }
    Ok(result)
}

/// Fetch a single group with channels and session status.
pub async fn get_group(
    base_url: &str,
    group_id: &str,
    beta_key: Option<&str>,
) -> Result<GroupInfo, ApiError> {
    let url = format!("{}/api/groups/{}", base_url, group_id);
    let client = build_client(beta_key);
    let resp = client.get(&url).send().await.map_err(anyhow::Error::from)?;
    check_beta_rejection(resp.status())?;
    let info: GroupInfo = resp.json().await.map_err(anyhow::Error::from)?;
    Ok(info)
}

/// Create a new group. Returns the created group info.
pub async fn create_group(
    base_url: &str,
    name: &str,
    beta_key: Option<&str>,
) -> Result<GroupInfo, ApiError> {
    let url = format!("{}/api/groups", base_url);
    let client = build_client(beta_key);
    let resp: CreateGroupResp = client
        .post(&url)
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .map_err(anyhow::Error::from)?
        .json()
        .await
        .map_err(anyhow::Error::from)?;
    Ok(GroupInfo {
        id: resp.id,
        name: resp.name,
        channels: Vec::new(),
    })
}

/// Redeem a single-use invite token against the signaling server.
///
/// The server verifies the token signature, marks the nonce as spent (preventing
/// replay), and issues a short-lived (120s) session token. Returns the session
/// token as 64 lowercase hex characters. The caller passes this as `server_token`
/// in `VoiceCommand::JoinSession` to authenticate the WebSocket connection.
///
/// Errors on network failure, 400 (invalid/expired token), or 409 (already used).
pub async fn redeem_invite(
    base_url: &str,
    token: &rip_identity::invite::InviteToken,
    beta_key: Option<&str>,
) -> Result<String, ApiError> {
    let http_base = base_url
        .replace("wss://", "https://")
        .replace("ws://", "http://");
    let url = format!("{}/api/invite/redeem", http_base);
    let client = build_client(beta_key);
    let resp = client
        .post(&url)
        .json(&serde_json::json!({ "token": token }))
        .send()
        .await
        .map_err(anyhow::Error::from)?;

    check_beta_rejection(resp.status())?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ApiError::Other(anyhow::anyhow!(
            "invite redemption failed ({}): {}",
            status,
            body
        )));
    }

    let json: serde_json::Value = resp.json().await.map_err(anyhow::Error::from)?;
    let session_token = json["session_token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing session_token in server response"))?
        .to_string();
    Ok(session_token)
}

/// Create a new channel in a group. Returns the channel info.
pub async fn create_channel(
    base_url: &str,
    group_id: &str,
    name: &str,
    beta_key: Option<&str>,
) -> Result<ChannelInfo, ApiError> {
    let url = format!("{}/api/groups/{}/channels", base_url, group_id);
    let client = build_client(beta_key);
    let resp: CreateChannelResp = client
        .post(&url)
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .map_err(anyhow::Error::from)?
        .json()
        .await
        .map_err(anyhow::Error::from)?;
    Ok(ChannelInfo {
        id: resp.id,
        name: resp.name,
        status: SessionStatus::Offline,
        participants: 0,
    })
}
