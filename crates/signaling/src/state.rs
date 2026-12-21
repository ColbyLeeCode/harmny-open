//! Shared server state: directory + active sessions.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use tokio::sync::{mpsc, RwLock};

use crate::protocol::{SessionStatus, SignalPayload};

/// Shared state for the signaling server.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<RwLock<Inner>>,
}

struct Inner {
    groups: HashMap<String, Group>,
    /// Active sessions keyed by "group_id/channel_id".
    sessions: HashMap<String, Session>,
    /// Session participants keyed by "group_id/channel_id".
    /// These persist across host changes and are re-registered with new hosts.
    session_participants: HashMap<String, Vec<SessionParticipant>>,
    /// Spent invite nonces: nonce bytes → expires_at unix secs.
    /// Prevents replay of single-use invite tokens.
    spent_nonces: HashMap<[u8; 8], u64>,
    /// Short-lived session tokens issued after invite redemption.
    /// Maps 32-byte token → issued_at unix secs. Valid for 120s.
    pending_sessions: HashMap<[u8; 32], u64>,
}

pub struct Group {
    pub id: String,
    pub name: String,
    pub channels: HashMap<String, Channel>,
}

pub struct Channel {
    pub id: String,
    pub name: String,
}

/// An active voice session on a channel.
pub struct Session {
    /// Sender to the SFU host's WebSocket task.
    pub host_tx: mpsc::UnboundedSender<String>,
    /// Connected clients: conn_id → sender to client's WebSocket task.
    pub clients: HashMap<u32, mpsc::UnboundedSender<String>>,
    /// Map conn_id → participant_id so we can exclude the sender when
    /// broadcasting to participants (host is a participant but not a client).
    pub conn_to_participant: HashMap<u32, u32>,
    /// Last heartbeat from the host.
    pub last_heartbeat: Instant,
    /// Next client connection ID to assign.
    pub next_conn_id: u32,
    /// Session status.
    pub status: SessionStatus,
    /// Name of the host (for SessionInfo messages).
    pub host_name: String,
}

/// A session participant who persists across host changes.
/// Their WebSocket to the signaling server stays open even when the host dies.
pub struct SessionParticipant {
    /// Unique participant ID (stable across host changes).
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Whether this participant is willing to host.
    pub can_host: bool,
    /// Sender to this participant's WebSocket task.
    pub tx: mpsc::UnboundedSender<String>,
    /// Whether this participant is currently the host.
    pub is_host: bool,
    /// Whether this participant is currently the standby.
    pub is_standby: bool,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(Inner {
                groups: HashMap::new(),
                sessions: HashMap::new(),
                session_participants: HashMap::new(),
                spent_nonces: HashMap::new(),
                pending_sessions: HashMap::new(),
            })),
        }
    }

    // ── Invite nonce enforcement ─────────────────────────────────────────────

    /// Mark an invite nonce as spent. Returns `true` if the nonce was fresh
    /// (caller should proceed), `false` if already spent (replay — reject).
    pub async fn spend_nonce(&self, nonce: [u8; 8], expires_at: u64) -> bool {
        let mut inner = self.inner.write().await;
        if inner.spent_nonces.contains_key(&nonce) {
            return false;
        }
        inner.spent_nonces.insert(nonce, expires_at);
        true
    }

    /// Issue a 32-byte cryptographic session token valid for 120 seconds.
    /// Returns the raw token bytes; encode as 64 lowercase hex chars for the wire.
    pub async fn issue_session_token(&self) -> [u8; 32] {
        let mut token = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut token);
        let now = unix_now();
        let mut inner = self.inner.write().await;
        inner.pending_sessions.insert(token, now);
        token
    }

    /// Consume a session token. Returns `true` if the token was valid (present
    /// and issued within the last 120 seconds). Removes it on success.
    pub async fn consume_session_token(&self, token: &[u8; 32]) -> bool {
        let mut inner = self.inner.write().await;
        if let Some(&issued_at) = inner.pending_sessions.get(token) {
            let age = unix_now().saturating_sub(issued_at);
            if age <= 120 {
                inner.pending_sessions.remove(token);
                return true;
            }
            // Expired — remove stale entry.
            inner.pending_sessions.remove(token);
        }
        false
    }

    /// Drop spent nonces whose invite has already expired. Call periodically.
    pub async fn reap_spent_nonces(&self, now_secs: u64) {
        let mut inner = self.inner.write().await;
        inner
            .spent_nonces
            .retain(|_, &mut expires_at| expires_at >= now_secs);
    }

    // ── Group management ────────────────────────────────────────────

    pub async fn create_group(&self, id: String, name: String) {
        let mut inner = self.inner.write().await;
        inner.groups.insert(
            id.clone(),
            Group {
                id,
                name,
                channels: HashMap::new(),
            },
        );
    }

    pub async fn list_groups(&self) -> Vec<(String, String)> {
        let inner = self.inner.read().await;
        inner
            .groups
            .values()
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect()
    }

    pub async fn get_group(
        &self,
        group_id: &str,
    ) -> Option<(String, String, Vec<(String, String)>)> {
        let inner = self.inner.read().await;
        inner.groups.get(group_id).map(|g| {
            let channels: Vec<(String, String)> = g
                .channels
                .values()
                .map(|c| (c.id.clone(), c.name.clone()))
                .collect();
            (g.id.clone(), g.name.clone(), channels)
        })
    }

    pub async fn create_channel(&self, group_id: &str, ch_id: String, name: String) -> bool {
        let mut inner = self.inner.write().await;
        if let Some(group) = inner.groups.get_mut(group_id) {
            group
                .channels
                .insert(ch_id.clone(), Channel { id: ch_id, name });
            true
        } else {
            false
        }
    }

    pub async fn get_channel_status(&self, group_id: &str, ch_id: &str) -> Option<SessionStatus> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        Some(
            inner
                .sessions
                .get(&key)
                .map(|s| s.status)
                .unwrap_or(SessionStatus::Offline),
        )
    }

    pub async fn get_channel_participants(&self, group_id: &str, ch_id: &str) -> u32 {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .sessions
            .get(&key)
            .map(|s| s.clients.len() as u32)
            .unwrap_or(0)
    }

    // ── Session management ──────────────────────────────────────────

    /// Register a host for a channel.
    ///
    /// Returns `false` if:
    /// - In server mode: the channel does not exist in the directory, or
    /// - A session is already active for this channel.
    pub async fn register_host(
        &self,
        group_id: &str,
        ch_id: &str,
        host_tx: mpsc::UnboundedSender<String>,
    ) -> bool {
        self.register_host_named(group_id, ch_id, host_tx, "Host".to_string())
            .await
    }

    /// Register a host with a display name.
    ///
    /// Returns `false` if:
    /// - In server mode (`group_id != ch_id`): the channel does not exist in the directory, or
    /// - A session is already active for this channel.
    ///
    /// Room/decentralized mode (`group_id == ch_id == room_hash`) skips the
    /// directory check because channels are not registered in `inner.groups`.
    pub async fn register_host_named(
        &self,
        group_id: &str,
        ch_id: &str,
        host_tx: mpsc::UnboundedSender<String>,
        host_name: String,
    ) -> bool {
        let mut inner = self.inner.write().await;

        // Server/legacy mode: group_id and ch_id are distinct short UUIDs.
        // Validate the channel actually exists in the directory.
        if group_id != ch_id {
            let channel_exists = inner
                .groups
                .get(group_id)
                .map(|g| g.channels.contains_key(ch_id))
                .unwrap_or(false);
            if !channel_exists {
                return false;
            }
        }

        let key = session_key(group_id, ch_id);
        if inner.sessions.contains_key(&key) {
            return false; // Session already active.
        }

        inner.sessions.insert(
            key,
            Session {
                host_tx,
                clients: HashMap::new(),
                conn_to_participant: HashMap::new(),
                last_heartbeat: Instant::now(),
                next_conn_id: 1,
                status: SessionStatus::Online,
                host_name,
            },
        );
        true
    }

    /// Remove a host session (host disconnected or heartbeat expired).
    pub async fn remove_session(&self, group_id: &str, ch_id: &str) {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        inner.sessions.remove(&key);
    }

    /// A previous host can disconnect after a replacement has registered.
    /// Check ownership and remove the session under the same write lock.
    pub async fn remove_if_current_host(
        &self,
        group: &str,
        channel: &str,
        host: &mpsc::UnboundedSender<String>,
    ) -> bool {
        let mut inner = self.inner.write().await;
        let key = session_key(group, channel);
        if inner
            .sessions
            .get(&key)
            .is_some_and(|s| s.host_tx.same_channel(host))
        {
            inner.sessions.remove(&key);
            return true;
        }
        false
    }

    /// Register a client on an active session. Returns conn_id or None.
    /// When participant_id is None (legacy /ws/client), use conn_id as participant for mapping.
    pub async fn register_client(
        &self,
        group_id: &str,
        ch_id: &str,
        participant_id: Option<u32>,
        client_tx: mpsc::UnboundedSender<String>,
    ) -> Option<u32> {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        let session = inner.sessions.get_mut(&key)?;

        let conn_id = session.next_conn_id;
        session.next_conn_id += 1;
        session.clients.insert(conn_id, client_tx);
        session
            .conn_to_participant
            .insert(conn_id, participant_id.unwrap_or(conn_id));
        Some(conn_id)
    }

    /// Remove a client from a session.
    pub async fn remove_client(&self, group_id: &str, ch_id: &str, conn_id: u32) {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        if let Some(session) = inner.sessions.get_mut(&key) {
            session.clients.remove(&conn_id);
            session.conn_to_participant.remove(&conn_id);
        }
    }

    /// Get the host sender for a session.
    pub async fn get_host_tx(
        &self,
        group_id: &str,
        ch_id: &str,
    ) -> Option<mpsc::UnboundedSender<String>> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner.sessions.get(&key).map(|s| s.host_tx.clone())
    }

    /// Get a client sender.
    pub async fn get_client_tx(
        &self,
        group_id: &str,
        ch_id: &str,
        conn_id: u32,
    ) -> Option<mpsc::UnboundedSender<String>> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .sessions
            .get(&key)
            .and_then(|s| s.clients.get(&conn_id).cloned())
    }

    /// Send a message to a specific client.
    pub async fn send_to_client(
        &self,
        group_id: &str,
        ch_id: &str,
        conn_id: u32,
        msg: &SignalPayload,
    ) {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        if let Some(session) = inner.sessions.get(&key) {
            if let Some(tx) = session.clients.get(&conn_id) {
                let json = serde_json::to_string(msg).unwrap();
                let _ = tx.send(json);
            }
        }
    }

    /// Broadcast a message to all clients (optionally excluding one).
    /// Use broadcast_to_participants when the host must also receive
    /// (host is a participant but not in session.clients).
    pub async fn broadcast_to_clients(
        &self,
        group_id: &str,
        ch_id: &str,
        exclude: Option<u32>,
        msg: &SignalPayload,
    ) {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        if let Some(session) = inner.sessions.get(&key) {
            let json = serde_json::to_string(msg).unwrap();
            for (&cid, tx) in &session.clients {
                if exclude == Some(cid) {
                    continue;
                }
                let _ = tx.send(json.clone());
            }
        }
    }

    /// Broadcast to all participants (including host), optionally excluding
    /// the sender by conn_id. Use for chat so the host receives client messages.
    /// Falls back to broadcast_to_clients when no participants (legacy /ws/client).
    pub async fn broadcast_to_participants_excluding_conn(
        &self,
        group_id: &str,
        ch_id: &str,
        exclude_conn_id: Option<u32>,
        msg: &SignalPayload,
    ) {
        let (exclude_participant, has_participants) = {
            let inner = self.inner.read().await;
            let key = session_key(group_id, ch_id);
            let exclude = inner
                .sessions
                .get(&key)
                .and_then(|s| exclude_conn_id.and_then(|c| s.conn_to_participant.get(&c).copied()));
            let has = inner
                .session_participants
                .get(&key)
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            (exclude, has)
        };
        if has_participants {
            self.broadcast_to_participants(group_id, ch_id, exclude_participant, msg)
                .await;
        } else {
            self.broadcast_to_clients(group_id, ch_id, exclude_conn_id, msg)
                .await;
        }
    }

    /// Update host heartbeat timestamp.
    pub async fn update_heartbeat(&self, group_id: &str, ch_id: &str) {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        if let Some(session) = inner.sessions.get_mut(&key) {
            session.last_heartbeat = Instant::now();
        }
    }

    /// Check for expired sessions (heartbeat timeout) and remove them.
    /// Returns list of (group_id, ch_id) that were removed.
    pub async fn reap_expired_sessions(&self, timeout_secs: u64) -> Vec<(String, String)> {
        let mut inner = self.inner.write().await;
        let now = Instant::now();
        let mut expired = Vec::new();

        inner.sessions.retain(|key, session| {
            if now.duration_since(session.last_heartbeat).as_secs() > timeout_secs {
                let parts: Vec<&str> = key.splitn(2, '/').collect();
                if parts.len() == 2 {
                    expired.push((parts[0].to_string(), parts[1].to_string()));
                }
                false
            } else {
                true
            }
        });

        expired
    }

    // ── Session participant management (Phase 9) ────────────────────

    /// Add a session participant. Returns a unique participant ID.
    ///
    /// If a participant with the same name already exists and their tx
    /// channel is closed (stale/ghost from a previous connection whose
    /// cleanup hasn't run yet), the stale entry is removed first.
    pub async fn add_participant(
        &self,
        group_id: &str,
        ch_id: &str,
        name: String,
        can_host: bool,
        tx: mpsc::UnboundedSender<String>,
    ) -> u32 {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        let participants = inner.session_participants.entry(key).or_default();

        // Evict stale ghost entries: same name AND their tx channel is
        // already closed (the old WebSocket task is gone).
        participants.retain(|p| {
            if p.name == name && p.tx.is_closed() {
                tracing::info!(
                    ghost_id = p.id, %name,
                    "Evicting stale participant entry (ghost)"
                );
                false
            } else {
                true
            }
        });

        // Assign a unique ID (max existing + 1, or 1 if empty).
        let id = participants.iter().map(|p| p.id).max().unwrap_or(0) + 1;

        participants.push(SessionParticipant {
            id,
            name,
            can_host,
            tx,
            is_host: false,
            is_standby: false,
        });

        id
    }

    /// Remove a session participant.
    pub async fn remove_participant(&self, group_id: &str, ch_id: &str, participant_id: u32) {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        if let Some(participants) = inner.session_participants.get_mut(&key) {
            participants.retain(|p| p.id != participant_id);
            if participants.is_empty() {
                inner.session_participants.remove(&key);
            }
        }
    }

    /// Check if a channel has an active session.
    pub async fn has_active_session(&self, group_id: &str, ch_id: &str) -> bool {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner.sessions.contains_key(&key)
    }

    /// Get the number of session participants (including host).
    pub async fn participant_count(&self, group_id: &str, ch_id: &str) -> usize {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .session_participants
            .get(&key)
            .map(|p| p.len())
            .unwrap_or(0)
    }

    /// Find the best host candidate without changing any flags (read-only).
    /// Used during migration so that the candidate isn't marked as host
    /// before they actually reconnect and start hosting.
    pub async fn find_host_candidate(&self, group_id: &str, ch_id: &str) -> Option<(u32, String)> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        let participants = inner.session_participants.get(&key)?;

        let candidate = participants.iter().find(|p| p.can_host && !p.is_host)?;

        Some((candidate.id, candidate.name.clone()))
    }

    /// Elect a host from session participants. Returns the elected participant's
    /// (id, name) or None if no eligible candidates.
    pub async fn elect_host(&self, group_id: &str, ch_id: &str) -> Option<(u32, String)> {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        let participants = inner.session_participants.get_mut(&key)?;

        // Pick the first can_host participant who isn't already the host.
        let candidate = participants.iter_mut().find(|p| p.can_host && !p.is_host)?;

        candidate.is_host = true;
        Some((candidate.id, candidate.name.clone()))
    }

    /// Elect a standby host from session participants.
    /// Returns the standby participant's (id, name) or None.
    pub async fn elect_standby(&self, group_id: &str, ch_id: &str) -> Option<(u32, String)> {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        let participants = inner.session_participants.get_mut(&key)?;

        // Clear old standby.
        for p in participants.iter_mut() {
            p.is_standby = false;
        }

        // Pick the first can_host participant who isn't the host.
        let candidate = participants.iter_mut().find(|p| p.can_host && !p.is_host)?;

        candidate.is_standby = true;
        Some((candidate.id, candidate.name.clone()))
    }

    /// Send a message to a specific session participant.
    pub async fn send_to_participant(
        &self,
        group_id: &str,
        ch_id: &str,
        participant_id: u32,
        msg: &SignalPayload,
    ) {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        if let Some(participants) = inner.session_participants.get(&key) {
            if let Some(p) = participants.iter().find(|p| p.id == participant_id) {
                let json = serde_json::to_string(msg).unwrap();
                let _ = p.tx.send(json);
            }
        }
    }

    /// Broadcast a message to all session participants (optionally excluding one).
    pub async fn broadcast_to_participants(
        &self,
        group_id: &str,
        ch_id: &str,
        exclude_id: Option<u32>,
        msg: &SignalPayload,
    ) {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        if let Some(participants) = inner.session_participants.get(&key) {
            let json = serde_json::to_string(msg).unwrap();
            for p in participants {
                if exclude_id == Some(p.id) {
                    continue;
                }
                let _ = p.tx.send(json.clone());
            }
        }
    }

    /// Get the current host's participant ID and name.
    pub async fn get_host_info(&self, group_id: &str, ch_id: &str) -> Option<(u32, String)> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .session_participants
            .get(&key)
            .and_then(|ps| ps.iter().find(|p| p.is_host))
            .map(|p| (p.id, p.name.clone()))
    }

    /// Get the standby's participant ID and name.
    pub async fn get_standby_info(&self, group_id: &str, ch_id: &str) -> Option<(u32, String)> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .session_participants
            .get(&key)
            .and_then(|ps| ps.iter().find(|p| p.is_standby))
            .map(|p| (p.id, p.name.clone()))
    }

    /// Mark a participant as no longer hosting. Used during migration.
    pub async fn clear_host_flag(&self, group_id: &str, ch_id: &str, participant_id: u32) {
        let mut inner = self.inner.write().await;
        let key = session_key(group_id, ch_id);
        if let Some(participants) = inner.session_participants.get_mut(&key) {
            if let Some(p) = participants.iter_mut().find(|p| p.id == participant_id) {
                p.is_host = false;
            }
        }
    }

    /// Get list of non-host participant names and IDs (for re-registration after migration).
    pub async fn get_non_host_participants(
        &self,
        group_id: &str,
        ch_id: &str,
    ) -> Vec<(u32, String, mpsc::UnboundedSender<String>)> {
        let inner = self.inner.read().await;
        let key = session_key(group_id, ch_id);
        inner
            .session_participants
            .get(&key)
            .map(|ps| {
                ps.iter()
                    .filter(|p| !p.is_host)
                    .map(|p| (p.id, p.name.clone(), p.tx.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn session_key(group_id: &str, ch_id: &str) -> String {
    format!("{}/{}", group_id, ch_id)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
