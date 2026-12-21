//! Wire protocol types for the signaling server.
//!
//! ## Three protocols
//!
//! - **Session participant ↔ Server** (`/ws/session`): Clients connect as
//!   session participants. The server may elect them as host via [`SignalPayload::BecomeHost`].
//! - **Client ↔ Server** (`/ws/client`): Legacy direct client connection.
//! - **Host ↔ Server** (`/ws/host`): The SFU host sends/receives [`HostToServer`]
//!   messages with routing info (conn_id) for client multiplexing.

use serde::{Deserialize, Serialize};

// ─── Signal payload (shared between host and client) ────────────────────────

/// Core signaling messages. Matches the SFU's `SignalMessage` but defined
/// here to avoid a circular crate dependency.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SignalPayload {
    Join {
        name: String,
    },
    Welcome {
        id: u32,
    },
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    ParticipantJoined {
        id: u32,
        name: String,
    },
    ParticipantLeft {
        id: u32,
    },

    // E2EE key exchange
    KeyAnnounce {
        id: u32,
        dh_public: String,
        signing_public: String,
        /// Ed25519 signature over (dh_public || signing_public) bytes.
        /// Proves the sender owns the signing key and the DH key was not
        /// tampered with in transit (MITM protection).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        /// Persistent identity public key (base64, from identity.key).
        /// Used by peers for credential/delegation issuance so that roles
        /// survive session restarts. Absent from legacy clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_public: Option<String>,
    },
    SenderKey {
        from_id: u32,
        to_id: u32,
        epoch: u8,
        wrapped_key: String,
    },
    KeyRotated {
        id: u32,
        epoch: u8,
    },

    // ── Session lifecycle (Phase 9) ─────────────────────────────
    /// Server → Client: you have been elected host. Start your SFU and
    /// register back as `/ws/host`.
    BecomeHost {
        /// Suggested media port for the SFU.
        media_port: u16,
        /// Suggested TCP signaling port for local SFU bridge.
        signal_port: u16,
    },

    /// Server → Client: the host has changed. Disconnect from the old
    /// SFU and wait — you will be re-registered with the new host
    /// automatically.
    HostChanged {
        /// Reason for the change.
        reason: String,
    },

    /// Server → Client: the session has ended (last participant left or
    /// no host available).
    SessionEnded,

    /// Server → Client: you have been designated as standby host.
    StandbyAssigned,

    /// Server → Client: you have been added to an existing session as a
    /// regular client. Normal signaling (Welcome, Offer, etc.) follows.
    SessionJoined,

    /// Server → Client: informational — current session state.
    SessionInfo {
        host_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        standby_name: Option<String>,
        participant_count: u32,
    },

    // ── VAD / speaking metadata ────────────────────────────────
    /// Client → SFU (via signaling): report local speaking level.
    Speaking {
        id: u32,
        /// Audio energy level (0.0 = silence, 1.0 = max).
        level: f32,
    },

    /// SFU → Client: current set of active speakers being forwarded.
    ActiveSpeakers {
        /// Participant IDs of active speakers, ordered by level (highest first).
        speakers: Vec<u32>,
    },

    // ── Text chat ────────────────────────────────────────────────
    /// Client → Room (broadcast): text chat message. E2EE uses ciphertext; no_e2ee uses text.
    ChatMessage {
        id: u32,
        name: String,
        /// Unix seconds (sender clock). For display and future sync.
        timestamp: u64,
        /// Plaintext caption (when no_e2ee). Cap at 2000 chars.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Base64 SFrame envelope for text (when E2EE). Same KeyStore as voice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ciphertext: Option<String>,
        /// Base64 image bytes (when no_e2ee). Cap at 8 MiB raw.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_data: Option<String>,
        /// Base64 encrypted image (when E2EE). Same KeyStore as voice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_ciphertext: Option<String>,
    },

    // ── Decentralized auth / credential exchange ────────────────
    /// Peer → Peers: present a membership credential so others learn your role.
    PresentCredential {
        credential: rip_identity::credential::MemberCredential,
        /// SFU participant ID of the sender (for matching to session slot).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender_id: Option<u32>,
        /// Delegation cert proving the issuer was authorized, when the
        /// credential was admin-signed (chain length 2).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegation: Option<rip_identity::delegation::AdminDelegation>,
    },

    /// Client → Host: present an invite token (no credential yet).
    PresentInvite {
        token: rip_identity::invite::InviteToken,
        member_pk: String,
    },

    /// Host → Client: challenge to prove identity key ownership.
    AuthChallenge {
        nonce: String,
    },

    /// Client → Host: signed response to an auth challenge.
    AuthResponse {
        signature: String,
    },

    /// Host → Room: relays a credential request to admins/owner.
    CredentialRequest {
        member_pk: String,
        invite: rip_identity::invite::InviteToken,
    },

    /// Admin → Client (via host): issued credential.
    CredentialIssued {
        credential: rip_identity::credential::MemberCredential,
        /// Delegation cert so the recipient can verify and re-present
        /// the full trust chain to peers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegation: Option<rip_identity::delegation::AdminDelegation>,
    },

    /// Owner → Admin: delegation certificate.
    DelegationIssued {
        delegation: rip_identity::delegation::AdminDelegation,
    },

    /// Issuer → Target: role change notification.
    RoleChanged {
        assignment: rip_identity::role::RoleAssignment,
    },

    /// Host → Client: updated channel list.
    ChannelSync {
        channels: Vec<rip_identity::channel::ChannelEntry>,
        signature: String,
    },

    /// Host → Room: a member has been revoked.
    Revoked {
        notice: rip_identity::revocation::RevocationNotice,
    },

    /// Host → Client: temporary session access granted (invite holder).
    TemporaryAdmit,

    /// Old host → new host (during migration): transfer spent invite nonces so
    /// the successor can enforce the host-side second gate without a cold start.
    SpentInviteNonces {
        nonces: Vec<rip_identity::storage::SpentNonce>,
    },
}

// ─── Host ↔ Signaling Server protocol ──────────────────────────────────────

/// Messages from the signaling server TO the SFU host.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerToHost {
    /// A new client connected and wants to join.
    ClientJoined { conn_id: u32, name: String },
    /// A client sent a signaling message.
    FromClient { conn_id: u32, msg: SignalPayload },
    /// A client disconnected.
    ClientLeft { conn_id: u32 },
    /// Server ping (expects Pong back).
    Ping,
}

/// Messages from the SFU host TO the signaling server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum HostToServer {
    /// Send a message to a specific client.
    ToClient { conn_id: u32, msg: SignalPayload },
    /// Broadcast a message to all clients (optionally excluding one).
    Broadcast {
        #[serde(skip_serializing_if = "Option::is_none")]
        exclude: Option<u32>,
        msg: SignalPayload,
    },
    /// Host heartbeat (keeps session alive).
    Pong,
}

// ─── Directory types (REST API) ─────────────────────────────────────────────

/// Group in the directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupInfo {
    pub id: String,
    pub name: String,
    pub channels: Vec<ChannelInfo>,
}

/// Channel in a group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub status: SessionStatus,
    pub participants: u32,
}

/// Session status for a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Offline,
    Starting,
    Online,
}

/// Request body for creating a group.
#[derive(Debug, Deserialize)]
pub struct CreateGroupRequest {
    pub name: String,
}

/// Request body for creating a channel.
#[derive(Debug, Deserialize)]
pub struct CreateChannelRequest {
    pub name: String,
}
