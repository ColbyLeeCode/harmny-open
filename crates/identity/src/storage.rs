//! On-disk storage for per-group credential and metadata files.

use crate::channel::ChannelEntry;
use crate::permissions::Permissions;
use crate::serde_helpers::{hex_12, hex_32, hex_64, hex_8};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Rendezvous hint embedded in invites and stored locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RendezvousHint {
    pub server_url: String,
    pub server_token: String,
}

/// An Ed25519 group-owner seed encrypted at rest.
///
/// Layout on disk (JSON):
/// - `nonce`: 24 hex chars (12 bytes, random)
/// - `ciphertext`: 96 hex chars (32-byte key + 16-byte GCM tag = 48 bytes)
///
/// The AES-256-GCM key is derived with HKDF-SHA-256 from the user's profile
/// identity seed (IKM) and the group public key (salt), so the owner seed is
/// useless without the profile's identity key file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedOwnerKey {
    #[serde(with = "hex_12")]
    pub nonce: [u8; 12],
    /// AES-256-GCM ciphertext of the 32-byte owner seed (32 + 16 = 48 bytes).
    #[serde(with = "hex_48")]
    pub ciphertext: [u8; 48],
}

mod hex_48 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8; 48], s: S) -> Result<S::Ok, S::Error> {
        let mut hex = String::with_capacity(96);
        for b in bytes {
            hex.push_str(&format!("{:02x}", b));
        }
        s.serialize_str(&hex)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 48], D::Error> {
        let hex = String::deserialize(d)?;
        if hex.len() != 96 {
            return Err(serde::de::Error::custom(format!(
                "expected 96 hex chars, got {}",
                hex.len()
            )));
        }
        let mut out = [0u8; 48];
        for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
            let hi = hex_nibble(chunk[0]).map_err(serde::de::Error::custom)?;
            let lo = hex_nibble(chunk[1]).map_err(serde::de::Error::custom)?;
            out[i] = (hi << 4) | lo;
        }
        Ok(out)
    }
    fn hex_nibble(c: u8) -> Result<u8, &'static str> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err("invalid hex character"),
        }
    }
}

const OWNER_KEY_WRAP_INFO: &[u8] = b"rip-disc-owner-key-wrap-v1";

/// Encrypt a group owner seed for storage.
///
/// `profile_seed` is the 32-byte Ed25519 seed of the user's profile identity
/// keypair. It acts as HKDF input keying material so the ciphertext is
/// worthless without the user's identity key file.
pub fn seal_owner_key(
    owner_seed: &[u8; 32],
    profile_seed: &[u8; 32],
    group_pk: &[u8; 32],
) -> Result<EncryptedOwnerKey> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    use hkdf::Hkdf;
    use rand::RngCore;
    use sha2::Sha256;

    let hk = Hkdf::<Sha256>::new(Some(group_pk), profile_seed);
    let mut wrap_key = [0u8; 32];
    hk.expand(OWNER_KEY_WRAP_INFO, &mut wrap_key)
        .expect("HKDF expand length is valid");

    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&wrap_key));
    let ct_vec = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), owner_seed.as_slice())
        .map_err(|_| anyhow::anyhow!("owner key encryption failed"))?;

    anyhow::ensure!(ct_vec.len() == 48, "unexpected ciphertext length");
    let mut ciphertext = [0u8; 48];
    ciphertext.copy_from_slice(&ct_vec);

    Ok(EncryptedOwnerKey {
        nonce: nonce_bytes,
        ciphertext,
    })
}

/// Decrypt a group owner seed from storage.
pub fn unseal_owner_key(
    enc: &EncryptedOwnerKey,
    profile_seed: &[u8; 32],
    group_pk: &[u8; 32],
) -> Result<[u8; 32]> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Key, Nonce};
    use hkdf::Hkdf;
    use sha2::Sha256;

    let hk = Hkdf::<Sha256>::new(Some(group_pk), profile_seed);
    let mut wrap_key = [0u8; 32];
    hk.expand(OWNER_KEY_WRAP_INFO, &mut wrap_key)
        .expect("HKDF expand length is valid");

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&wrap_key));
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&enc.nonce), enc.ciphertext.as_slice())
        .map_err(|_| anyhow::anyhow!("owner key decryption failed (wrong profile or tampered)"))?;

    anyhow::ensure!(plaintext.len() == 32, "decrypted key has wrong length");
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&plaintext);
    Ok(seed)
}

/// A spent invite nonce recorded by the host peer (second enforcement gate).
///
/// The signaling server is the primary gate; the host tracks these as
/// defence-in-depth and for migration handoff so the new host inherits state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpentNonce {
    #[serde(with = "hex_8")]
    pub nonce: [u8; 8],
    /// Unix timestamp at which the originating invite expires.
    /// Used for garbage collection — nonces older than this are safe to drop.
    pub expires_at: u64,
}

/// Per-group data stored on the member's device.
///
/// Owner stores `owner_key`; admins store `delegation`; regular members
/// store neither. All members store their `credential` once issued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalGroupData {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    pub group_name: String,
    pub channels: Vec<ChannelEntry>,
    pub rendezvous: RendezvousHint,

    pub credential: Option<StoredCredential>,
    /// This user's own admin delegation (if they ARE an admin).
    pub delegation: Option<StoredDelegation>,
    /// The delegation cert used by the admin who issued this user's
    /// credential. Stored so the member can present it to peers for
    /// full chain verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_delegation: Option<StoredDelegation>,
    /// Group owner seed, AES-256-GCM encrypted under a key derived from the
    /// user's profile identity seed. Never stored in plaintext.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_key_enc: Option<EncryptedOwnerKey>,

    #[serde(default)]
    pub revocations: Vec<StoredRevocation>,
    pub pending_invite: Option<StoredInvite>,
    /// Invite nonces consumed by this host (host-side second gate).
    /// Persisted so the host can hand off the list to its successor on migration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spent_invite_nonces: Vec<SpentNonce>,
}

/// Serializable credential (field layout mirrors `MemberCredential`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCredential {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    #[serde(with = "hex_32")]
    pub member_pk: [u8; 32],
    pub display_name: String,
    pub permissions: Permissions,
    pub issued_at: u64,
    #[serde(with = "hex_32")]
    pub issuer_pk: [u8; 32],
    #[serde(with = "hex_64")]
    pub signature: [u8; 64],
}

/// Serializable admin delegation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredDelegation {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    #[serde(with = "hex_32")]
    pub delegate_pk: [u8; 32],
    pub permissions_grantable: Permissions,
    pub expires_at: Option<u64>,
    pub issued_at: u64,
    #[serde(with = "hex_64")]
    pub signature: [u8; 64],
}

impl From<crate::delegation::AdminDelegation> for StoredDelegation {
    fn from(d: crate::delegation::AdminDelegation) -> Self {
        Self {
            group_pk: d.group_pk,
            delegate_pk: d.delegate_pk,
            permissions_grantable: d.permissions_grantable,
            expires_at: d.expires_at,
            issued_at: d.issued_at,
            signature: d.signature,
        }
    }
}

/// Serializable revocation notice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRevocation {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    #[serde(with = "hex_32")]
    pub revoked_pk: [u8; 32],
    pub reason: String,
    pub timestamp: u64,
    #[serde(with = "hex_32")]
    pub issuer_pk: [u8; 32],
    #[serde(with = "hex_64")]
    pub signature: [u8; 64],
}

/// Serializable invite token stored while pending credential issuance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredInvite {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    pub group_name: String,
    pub channels: Vec<ChannelEntry>,
    pub permissions: Permissions,
    pub expires_at: u64,
    #[serde(with = "hex_8")]
    pub nonce: [u8; 8],
    pub rendezvous: RendezvousHint,
    #[serde(with = "hex_32")]
    pub issuer_pk: [u8; 32],
    #[serde(with = "hex_64")]
    pub signature: [u8; 64],
}

/// Derive the filename for a group credential file: hex-encoded
/// `SHA-256(group_pk)` with `.json` extension.
pub fn group_filename(group_pk: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    let hash: [u8; 32] = Sha256::digest(group_pk).into();
    let mut s = String::with_capacity(64 + 5);
    for b in &hash {
        s.push_str(&format!("{:02x}", b));
    }
    s.push_str(".json");
    s
}

/// Save a `LocalGroupData` to the profile's credentials directory.
pub fn save_group_data(credentials_dir: &Path, data: &LocalGroupData) -> Result<()> {
    std::fs::create_dir_all(credentials_dir)?;
    let filename = group_filename(&data.group_pk);
    let path = credentials_dir.join(&filename);
    let json = serde_json::to_string_pretty(data).context("serializing group data")?;
    std::fs::write(&path, json).with_context(|| format!("writing {}", path.display()))
}

/// Load all `LocalGroupData` files from a profile's credentials directory.
pub fn load_all_groups(credentials_dir: &Path) -> Result<Vec<LocalGroupData>> {
    if !credentials_dir.exists() {
        return Ok(Vec::new());
    }
    let mut groups = Vec::new();
    for entry in std::fs::read_dir(credentials_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let data = std::fs::read_to_string(&path)?;
            match serde_json::from_str::<LocalGroupData>(&data) {
                Ok(g) => groups.push(g),
                Err(e) => {
                    eprintln!("warning: skipping {}: {}", path.display(), e);
                }
            }
        }
    }
    Ok(groups)
}

/// Merge a new channel list into existing local data, preserving any
/// channels not present in `incoming`.
pub fn merge_channels(existing: &mut Vec<ChannelEntry>, incoming: &[ChannelEntry]) {
    for ch in incoming {
        if !existing.iter().any(|e| e.id == ch.id) {
            existing.push(ch.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_group_data() -> LocalGroupData {
        LocalGroupData {
            group_pk: [1u8; 32],
            group_name: "Test Group".into(),
            channels: vec![ChannelEntry {
                name: "general".into(),
                id: [2u8; 32],
            }],
            rendezvous: RendezvousHint {
                server_url: "wss://example.com".into(),
                server_token: "tok123".into(),
            },
            credential: None,
            delegation: None,
            issuer_delegation: None,
            owner_key_enc: None,
            revocations: vec![],
            pending_invite: None,
            spent_invite_nonces: vec![],
        }
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempdir().unwrap();
        let data = sample_group_data();
        save_group_data(dir.path(), &data).unwrap();

        let loaded = load_all_groups(dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].group_name, "Test Group");
        assert_eq!(loaded[0].group_pk, [1u8; 32]);
        assert_eq!(loaded[0].channels.len(), 1);
        assert!(loaded[0].owner_key_enc.is_none());
    }

    #[test]
    fn seal_unseal_owner_key_roundtrip() {
        let profile_seed = [7u8; 32];
        let group_pk = [1u8; 32];
        let owner_seed = [42u8; 32];

        let enc = seal_owner_key(&owner_seed, &profile_seed, &group_pk).unwrap();
        let recovered = unseal_owner_key(&enc, &profile_seed, &group_pk).unwrap();
        assert_eq!(recovered, owner_seed);
    }

    #[test]
    fn seal_wrong_profile_seed_fails() {
        let profile_seed = [7u8; 32];
        let wrong_seed = [8u8; 32];
        let group_pk = [1u8; 32];
        let owner_seed = [42u8; 32];

        let enc = seal_owner_key(&owner_seed, &profile_seed, &group_pk).unwrap();
        assert!(
            unseal_owner_key(&enc, &wrong_seed, &group_pk).is_err(),
            "wrong profile seed must not decrypt owner key"
        );
    }

    #[test]
    fn seal_same_seed_produces_unique_ciphertexts() {
        let profile_seed = [7u8; 32];
        let group_pk = [1u8; 32];
        let owner_seed = [42u8; 32];

        let a = seal_owner_key(&owner_seed, &profile_seed, &group_pk).unwrap();
        let b = seal_owner_key(&owner_seed, &profile_seed, &group_pk).unwrap();
        assert_ne!(a.nonce, b.nonce, "random nonces must differ");
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn save_load_with_encrypted_owner_key() {
        let dir = tempdir().unwrap();
        let profile_seed = [9u8; 32];
        let group_pk = [1u8; 32];
        let owner_seed = [55u8; 32];

        let enc = seal_owner_key(&owner_seed, &profile_seed, &group_pk).unwrap();
        let mut data = sample_group_data();
        data.owner_key_enc = Some(enc);
        save_group_data(dir.path(), &data).unwrap();

        let loaded = load_all_groups(dir.path()).unwrap();
        let enc2 = loaded[0].owner_key_enc.as_ref().unwrap();
        let recovered = unseal_owner_key(enc2, &profile_seed, &group_pk).unwrap();
        assert_eq!(recovered, owner_seed);
    }

    #[test]
    fn group_filename_deterministic() {
        let pk = [42u8; 32];
        assert_eq!(group_filename(&pk), group_filename(&pk));
    }

    #[test]
    fn merge_channels_adds_new() {
        let mut existing = vec![ChannelEntry {
            name: "general".into(),
            id: [1u8; 32],
        }];
        let incoming = vec![
            ChannelEntry {
                name: "general".into(),
                id: [1u8; 32],
            },
            ChannelEntry {
                name: "voice".into(),
                id: [2u8; 32],
            },
        ];
        merge_channels(&mut existing, &incoming);
        assert_eq!(existing.len(), 2);
    }

    #[test]
    fn merge_channels_no_duplicates() {
        let mut existing = vec![ChannelEntry {
            name: "general".into(),
            id: [1u8; 32],
        }];
        let incoming = vec![ChannelEntry {
            name: "general".into(),
            id: [1u8; 32],
        }];
        merge_channels(&mut existing, &incoming);
        assert_eq!(existing.len(), 1);
    }

    #[test]
    fn load_empty_dir() {
        let dir = tempdir().unwrap();
        let groups = load_all_groups(dir.path()).unwrap();
        assert!(groups.is_empty());
    }

    #[test]
    fn load_nonexistent_dir() {
        let dir = tempdir().unwrap();
        let groups = load_all_groups(&dir.path().join("nonexistent")).unwrap();
        assert!(groups.is_empty());
    }
}
