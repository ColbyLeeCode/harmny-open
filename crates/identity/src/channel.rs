//! Channel ID derivation and room hash computation.

use crate::serde_helpers::hex_32;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A named channel within a group. The `id` is deterministically derived
/// from the group public key and the channel name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelEntry {
    pub name: String,
    #[serde(with = "hex_32")]
    pub id: [u8; 32],
}

/// Derive a deterministic channel ID: `SHA-256(group_pk || channel_name)`.
pub fn derive_channel_id(group_pk: &[u8; 32], name: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(group_pk);
    hasher.update(name.as_bytes());
    hasher.finalize().into()
}

/// Derive an opaque room hash for signaling: hex-encoded
/// `SHA-256(group_pk || channel_id)`.
pub fn derive_room_hash(group_pk: &[u8; 32], channel_id: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(group_pk);
    hasher.update(channel_id);
    let hash: [u8; 32] = hasher.finalize().into();
    hex_encode(&hash)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_id_deterministic() {
        let pk = [42u8; 32];
        let a = derive_channel_id(&pk, "general");
        let b = derive_channel_id(&pk, "general");
        assert_eq!(a, b);
    }

    #[test]
    fn channel_id_differs_by_name() {
        let pk = [42u8; 32];
        let a = derive_channel_id(&pk, "general");
        let b = derive_channel_id(&pk, "voice");
        assert_ne!(a, b);
    }

    #[test]
    fn channel_id_differs_by_group() {
        let a = derive_channel_id(&[1u8; 32], "general");
        let b = derive_channel_id(&[2u8; 32], "general");
        assert_ne!(a, b);
    }

    #[test]
    fn room_hash_deterministic() {
        let pk = [42u8; 32];
        let ch = derive_channel_id(&pk, "general");
        let a = derive_room_hash(&pk, &ch);
        let b = derive_room_hash(&pk, &ch);
        assert_eq!(a, b);
    }

    #[test]
    fn room_hash_is_hex_64_chars() {
        let pk = [42u8; 32];
        let ch = derive_channel_id(&pk, "test");
        let hash = derive_room_hash(&pk, &ch);
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
