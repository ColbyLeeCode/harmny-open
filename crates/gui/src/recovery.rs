//! Crash recovery: persist session state to enable rejoin after restart.
//!
//! On entering a voice session, we write a small state file to disk.
//! On app startup, if the file exists, we offer the user a chance to
//! rejoin their previous session.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;
use tracing::{debug, info, warn};

/// Persisted session state for crash recovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    /// Signaling server URL.
    pub signal_url: String,
    /// Group ID the user was in.
    pub group_id: String,
    /// Channel ID the user was in.
    pub channel_id: String,
    /// Display name.
    pub user_name: String,
    /// Channel name (for display in the rejoin prompt).
    pub channel_name: String,
    /// Unix timestamp when the session was joined.
    pub joined_at: u64,
}

impl SessionState {
    /// Maximum age (in seconds) of a recovery file before we discard it.
    /// Sessions older than 5 minutes are unlikely to still be active.
    const MAX_AGE_SECS: u64 = 300;
}

/// Save session state for crash recovery.
pub fn save_session(state: &SessionState) {
    let path = state_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(state) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                warn!(%e, "Failed to save session recovery state");
            } else {
                debug!(path = %path.display(), "Session state saved for crash recovery");
            }
        }
        Err(e) => warn!(%e, "Failed to serialize session state"),
    }
}

/// Clear the recovery state (call on clean disconnect).
pub fn clear_session() {
    let path = state_file_path();
    if path.exists() {
        let _ = std::fs::remove_file(&path);
        debug!("Session recovery state cleared");
    }
}

/// Check for a recoverable session on startup.
///
/// Returns `Some(state)` if there is a recent session state file,
/// indicating the app may have crashed while in a call.
pub fn check_recovery() -> Option<SessionState> {
    let path = state_file_path();
    let data = std::fs::read_to_string(&path).ok()?;
    let state: SessionState = match serde_json::from_str(&data) {
        Ok(s) => s,
        Err(e) => {
            warn!(%e, "Corrupt recovery file, removing");
            let _ = std::fs::remove_file(&path);
            return None;
        }
    };

    // Check age.
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if now.saturating_sub(state.joined_at) > SessionState::MAX_AGE_SECS {
        info!(
            age_secs = now - state.joined_at,
            "Recovery file too old, discarding"
        );
        let _ = std::fs::remove_file(&path);
        return None;
    }

    info!(
        channel = %state.channel_name,
        server = %state.signal_url,
        "Recoverable session found"
    );
    Some(state)
}

/// Get the current Unix timestamp.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn state_file_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("harmny-community")
        .join("session_recovery.json")
}
