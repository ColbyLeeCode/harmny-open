//! TCP signaling protocol for SFU <-> client communication.
//!
//! Uses newline-delimited JSON over TCP. Each message is a single line
//! terminated by `\n`.

use serde::{Deserialize, Serialize};

/// Messages exchanged between SFU and client over TCP.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SignalMessage {
    /// Client → SFU: request to join the session.
    Join { name: String },

    /// SFU → Client: assigned participant ID.
    Welcome { id: u32 },

    /// SFU → Client or Client → SFU: SDP offer.
    Offer { sdp: String },

    /// Client → SFU or SFU → Client: SDP answer.
    Answer { sdp: String },

    /// SFU → Client: a new participant joined.
    ParticipantJoined { id: u32, name: String },

    /// SFU → Client: a participant left.
    ParticipantLeft { id: u32 },

    // ── E2EE key exchange (Phase 7) ─────────────────────────────
    /// Client → SFU (broadcast): announce DH public key + signing key.
    /// SFU relays to all other participants.
    KeyAnnounce {
        id: u32,
        /// X25519 public key (base64).
        dh_public: String,
        /// Ed25519 verifying key (base64).
        signing_public: String,
        /// Ed25519 signature over (dh_public || signing_public) bytes.
        /// Proves the sender owns the signing key (MITM protection).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        /// Persistent identity public key (base64, from identity.key).
        /// Absent from legacy clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_public: Option<String>,
    },

    /// Client → SFU (broadcast): encrypted sender key for a specific peer.
    /// SFU relays to all (only `to_id` can decrypt).
    SenderKey {
        from_id: u32,
        to_id: u32,
        epoch: u8,
        /// AES-256-GCM wrapped sender key (base64).
        wrapped_key: String,
    },

    /// Client → SFU (broadcast): notify that sender rotated their key.
    /// New SenderKey messages follow for each peer.
    KeyRotated { id: u32, epoch: u8 },

    // ── VAD / speaking metadata (Phase 10) ──────────────────────
    /// Client → SFU: report local speaking level.
    /// The SFU uses this for top-K speaker selection.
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
}

/// Read one newline-delimited JSON message from a TCP stream.
pub async fn read_message(
    reader: &mut tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> anyhow::Result<SignalMessage> {
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        anyhow::bail!("Connection closed");
    }
    let msg: SignalMessage = serde_json::from_str(line.trim())?;
    Ok(msg)
}

/// Write one newline-delimited JSON message to a TCP stream.
pub async fn write_message(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    msg: &SignalMessage,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut json = serde_json::to_string(msg)?;
    json.push('\n');
    writer.write_all(json.as_bytes()).await?;
    Ok(())
}
