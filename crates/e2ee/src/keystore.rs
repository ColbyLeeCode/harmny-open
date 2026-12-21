//! Per-sender key management for E2EE media.
//!
//! [`KeyStore`] manages:
//! - The local participant's sender key + epoch (for encrypting outgoing audio)
//! - Per-peer decryption keys (for decrypting incoming audio from each sender)
//! - Key wrapping/unwrapping using X25519 DH shared secrets
//! - Key rotation on membership changes
//!
//! ## Key identification
//!
//! The `key_id` byte in the SFrame envelope encodes the sender's participant
//! ID (as `u8`). This allows the receiver to look up the correct decryption
//! key without needing a Mid → sender_id mapping from the SFU.
//!
//! ## Rekey protocol
//!
//! - **On join**: Existing members send their current sender keys (wrapped) to
//!   the new member. The new member sends its sender key to all existing members.
//! - **On leave**: All remaining members rotate their sender keys and
//!   redistribute. The departed member's old key is removed.

use std::collections::HashMap;

use rand::RngCore;

use crate::frame::{FrameCryptor, FrameDecryptor};

/// Manages encryption/decryption keys for all participants in a session.
pub struct KeyStore {
    /// This participant's ID (used as key_id in envelopes).
    my_id: u32,
    /// This participant's current sender key (random AES-256 key).
    my_sender_key: [u8; 32],
    /// Current key epoch (incremented on each rotation).
    my_epoch: u8,
    /// Encryptor for outgoing frames (uses my_sender_key).
    encryptor: FrameCryptor,
    /// Per-sender decryption state: sender_id → (epoch, decryptor).
    /// During key transitions, we keep the previous key briefly.
    peers: HashMap<u32, PeerKeyState>,
}

/// Decryption state for a single peer sender.
struct PeerKeyState {
    /// Current epoch.
    epoch: u8,
    /// Current key decryptor.
    current: FrameDecryptor,
    /// Previous key decryptor (kept during transition).
    previous: Option<FrameDecryptor>,
}

impl KeyStore {
    /// Create a new KeyStore for a participant. Generates a random sender key.
    pub fn new(my_id: u32) -> Self {
        let mut sender_key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut sender_key);
        let key_id = (my_id & 0xFF) as u8;
        let encryptor = FrameCryptor::new(&sender_key, key_id);

        Self {
            my_id,
            my_sender_key: sender_key,
            my_epoch: 0,
            encryptor,
            peers: HashMap::new(),
        }
    }

    /// This participant's current sender key (for wrapping and distribution).
    pub fn my_sender_key(&self) -> &[u8; 32] {
        &self.my_sender_key
    }

    /// Current epoch of this participant's sender key.
    pub fn my_epoch(&self) -> u8 {
        self.my_epoch
    }

    /// This participant's ID.
    pub fn my_id(&self) -> u32 {
        self.my_id
    }

    /// Encrypt an outgoing audio frame with this participant's sender key.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Vec<u8> {
        self.encryptor.encrypt(plaintext)
    }

    /// Decrypt an incoming audio frame from any known sender.
    ///
    /// Reads `key_id` from the envelope to identify the sender, then tries
    /// the current key. If that fails and a previous key exists (rekey
    /// transition), tries the previous key.
    pub fn decrypt(&self, envelope: &[u8]) -> anyhow::Result<Vec<u8>> {
        let key_id = FrameDecryptor::peek_key_id(envelope)
            .ok_or_else(|| anyhow::anyhow!("Envelope too short to read key_id"))?;

        let sender_id = key_id as u32;

        let peer = self.peers.get(&sender_id).ok_or_else(|| {
            anyhow::anyhow!("No key for sender {} (key_id={})", sender_id, key_id)
        })?;

        // Try current key first.
        match peer.current.decrypt(envelope) {
            Ok(plaintext) => return Ok(plaintext),
            Err(_) => {
                // Try previous key if available (rekey transition).
                if let Some(ref prev) = peer.previous {
                    return prev.decrypt(envelope);
                }
            }
        }

        anyhow::bail!(
            "Decryption failed for sender {} epoch {}",
            sender_id,
            peer.epoch
        )
    }

    /// Add or update a peer's sender key.
    ///
    /// If the peer already has a key, the old key is kept as `previous`
    /// for a transition period (to handle in-flight frames).
    pub fn add_peer_key(&mut self, sender_id: u32, epoch: u8, key: [u8; 32]) {
        let new_decryptor = FrameDecryptor::new(&key);

        if let Some(existing) = self.peers.get_mut(&sender_id) {
            // Rotate: current → previous, new → current.
            let old_current = std::mem::replace(&mut existing.current, new_decryptor);
            existing.previous = Some(old_current);
            existing.epoch = epoch;
            tracing::info!(sender_id, epoch, "Peer key updated (previous key retained)");
        } else {
            self.peers.insert(
                sender_id,
                PeerKeyState {
                    epoch,
                    current: new_decryptor,
                    previous: None,
                },
            );
            tracing::info!(sender_id, epoch, "Peer key added");
        }
    }

    /// Remove a peer's key (when they leave the session).
    pub fn remove_peer(&mut self, sender_id: u32) {
        self.peers.remove(&sender_id);
        tracing::info!(sender_id, "Peer key removed");
    }

    /// Check if we have a key for a given sender.
    pub fn has_peer_key(&self, sender_id: u32) -> bool {
        self.peers.contains_key(&sender_id)
    }

    /// Number of peers with registered keys.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// Rotate this participant's sender key. Generates a new random key,
    /// increments the epoch, and creates a new encryptor.
    ///
    /// After rotation, the caller must redistribute the new key to all peers.
    pub fn rotate(&mut self) {
        let mut new_key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut new_key);
        self.my_epoch = self.my_epoch.wrapping_add(1);
        self.my_sender_key = new_key;
        let key_id = (self.my_id & 0xFF) as u8;
        self.encryptor = FrameCryptor::new(&new_key, key_id);
        tracing::info!(epoch = self.my_epoch, "Sender key rotated");
    }

    /// Wrap (encrypt) a sender key using a DH shared secret.
    ///
    /// Blob layout: `[random_11_bytes (nonce suffix)][AES-GCM ciphertext (32 + 16 bytes)]`
    /// Nonce = `epoch || random_11_bytes` — 88 bits of randomness prevent nonce reuse
    /// across epoch rollovers that would otherwise repeat after 256 rotations.
    pub fn wrap_key(key: &[u8; 32], epoch: u8, shared_secret: &[u8; 32]) -> Vec<u8> {
        use aes_gcm::aead::{Aead, KeyInit, Payload};
        use aes_gcm::{Aes256Gcm, Key, Nonce};

        let mut random_suffix = [0u8; 11];
        rand::rngs::OsRng.fill_bytes(&mut random_suffix);

        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[0] = epoch;
        nonce_bytes[1..].copy_from_slice(&random_suffix);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let aad = [epoch];
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(shared_secret));

        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: key.as_slice(),
                    aad: &aad,
                },
            )
            .expect("Key wrapping should not fail");

        // Prepend the random suffix so the receiver can reconstruct the nonce.
        let mut blob = Vec::with_capacity(11 + ciphertext.len());
        blob.extend_from_slice(&random_suffix);
        blob.extend(ciphertext);
        blob
    }

    /// Unwrap (decrypt) a sender key using a DH shared secret.
    ///
    /// Expects the blob produced by [`wrap_key`]:
    /// `[11-byte nonce suffix][48-byte AES-GCM ciphertext]` = 59 bytes total.
    pub fn unwrap_key(
        wrapped: &[u8],
        epoch: u8,
        shared_secret: &[u8; 32],
    ) -> anyhow::Result<[u8; 32]> {
        use aes_gcm::aead::{Aead, KeyInit, Payload};
        use aes_gcm::{Aes256Gcm, Key, Nonce};

        const NONCE_SUFFIX_LEN: usize = 11;
        const CIPHERTEXT_LEN: usize = 32 + 16; // key + GCM tag
        anyhow::ensure!(
            wrapped.len() == NONCE_SUFFIX_LEN + CIPHERTEXT_LEN,
            "wrapped key has unexpected length: {} (expected {})",
            wrapped.len(),
            NONCE_SUFFIX_LEN + CIPHERTEXT_LEN
        );

        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[0] = epoch;
        nonce_bytes[1..].copy_from_slice(&wrapped[..NONCE_SUFFIX_LEN]);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let aad = [epoch];
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(shared_secret));

        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &wrapped[NONCE_SUFFIX_LEN..],
                    aad: &aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("Key unwrap failed (wrong shared secret or tampered)"))?;

        anyhow::ensure!(
            plaintext.len() == 32,
            "Unwrapped key has wrong length: {}",
            plaintext.len()
        );

        let mut key = [0u8; 32];
        key.copy_from_slice(&plaintext);
        Ok(key)
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_with_peer_key() {
        let mut alice_store = KeyStore::new(1);
        let mut bob_store = KeyStore::new(2);

        // Bob adds Alice's sender key.
        bob_store.add_peer_key(1, 0, *alice_store.my_sender_key());

        // Alice adds Bob's sender key.
        alice_store.add_peer_key(2, 0, *bob_store.my_sender_key());

        // Alice encrypts → Bob decrypts.
        let envelope = alice_store.encrypt(b"hello from Alice");
        let plaintext = bob_store.decrypt(&envelope).unwrap();
        assert_eq!(plaintext, b"hello from Alice");

        // Bob encrypts → Alice decrypts.
        let envelope = bob_store.encrypt(b"hello from Bob");
        let plaintext = alice_store.decrypt(&envelope).unwrap();
        assert_eq!(plaintext, b"hello from Bob");
    }

    #[test]
    fn unknown_sender_fails() {
        let mut alice_store = KeyStore::new(1);
        let bob_store = KeyStore::new(2);

        // Bob does NOT have Alice's key.
        let envelope = alice_store.encrypt(b"secret");
        let result = bob_store.decrypt(&envelope);
        assert!(result.is_err());
    }

    #[test]
    fn key_rotation_with_transition() {
        let mut alice_store = KeyStore::new(1);
        let mut bob_store = KeyStore::new(2);

        // Initial key exchange.
        bob_store.add_peer_key(1, 0, *alice_store.my_sender_key());

        // Alice sends a frame with old key.
        let old_envelope = alice_store.encrypt(b"old key frame");

        // Alice rotates.
        alice_store.rotate();
        assert_eq!(alice_store.my_epoch(), 1);

        // Bob receives new key.
        bob_store.add_peer_key(1, 1, *alice_store.my_sender_key());

        // Bob can decrypt BOTH old (in-flight) and new frames.
        let old_plaintext = bob_store.decrypt(&old_envelope).unwrap();
        assert_eq!(old_plaintext, b"old key frame");

        let new_envelope = alice_store.encrypt(b"new key frame");
        let new_plaintext = bob_store.decrypt(&new_envelope).unwrap();
        assert_eq!(new_plaintext, b"new key frame");
    }

    #[test]
    fn wrap_unwrap_sender_key() {
        let shared_secret = [42u8; 32];
        let sender_key = [7u8; 32];
        let epoch = 0;

        let wrapped = KeyStore::wrap_key(&sender_key, epoch, &shared_secret);
        assert_ne!(wrapped.as_slice(), sender_key.as_slice());
        // 11-byte nonce suffix + 32-byte key + 16-byte GCM tag
        assert_eq!(wrapped.len(), 11 + 32 + 16);

        let unwrapped = KeyStore::unwrap_key(&wrapped, epoch, &shared_secret).unwrap();
        assert_eq!(unwrapped, sender_key);
    }

    #[test]
    fn wrap_same_epoch_produces_unique_blobs() {
        // Nonce reuse would allow XOR-cancellation of ciphertexts; verify randomness.
        let shared_secret = [1u8; 32];
        let key = [2u8; 32];
        let a = KeyStore::wrap_key(&key, 0, &shared_secret);
        let b = KeyStore::wrap_key(&key, 0, &shared_secret);
        assert_ne!(
            a, b,
            "Two wraps of the same epoch must produce different blobs"
        );
    }

    #[test]
    fn wrap_wrong_secret_fails() {
        let secret1 = [42u8; 32];
        let secret2 = [99u8; 32];
        let sender_key = [7u8; 32];

        let wrapped = KeyStore::wrap_key(&sender_key, 0, &secret1);
        let result = KeyStore::unwrap_key(&wrapped, 0, &secret2);
        assert!(result.is_err());
    }

    #[test]
    fn remove_peer_prevents_decrypt() {
        let mut alice_store = KeyStore::new(1);
        let mut bob_store = KeyStore::new(2);

        bob_store.add_peer_key(1, 0, *alice_store.my_sender_key());
        let envelope = alice_store.encrypt(b"before removal");
        assert!(bob_store.decrypt(&envelope).is_ok());

        bob_store.remove_peer(1);
        let envelope2 = alice_store.encrypt(b"after removal");
        assert!(bob_store.decrypt(&envelope2).is_err());
    }

    #[test]
    fn full_dh_key_exchange() {
        use crate::identity::Identity;

        let alice_id = Identity::generate();
        let bob_id = Identity::generate();

        let mut alice_store = KeyStore::new(1);
        let mut bob_store = KeyStore::new(2);

        // DH key agreement.
        let shared_ab = alice_id.dh_shared_secret(&bob_id.dh_public_bytes());
        let shared_ba = bob_id.dh_shared_secret(&alice_id.dh_public_bytes());
        assert_eq!(shared_ab, shared_ba);

        // Alice wraps her sender key for Bob.
        let wrapped = KeyStore::wrap_key(alice_store.my_sender_key(), 0, &shared_ab);
        // Bob unwraps.
        let alice_key = KeyStore::unwrap_key(&wrapped, 0, &shared_ba).unwrap();
        bob_store.add_peer_key(1, 0, alice_key);

        // Bob wraps his sender key for Alice.
        let wrapped = KeyStore::wrap_key(bob_store.my_sender_key(), 0, &shared_ba);
        let bob_key = KeyStore::unwrap_key(&wrapped, 0, &shared_ab).unwrap();
        alice_store.add_peer_key(2, 0, bob_key);

        // Bidirectional audio.
        let env = alice_store.encrypt(b"alice audio");
        assert_eq!(bob_store.decrypt(&env).unwrap(), b"alice audio");

        let env = bob_store.encrypt(b"bob audio");
        assert_eq!(alice_store.decrypt(&env).unwrap(), b"bob audio");
    }
}
