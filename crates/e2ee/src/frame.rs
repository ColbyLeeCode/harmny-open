//! Frame-level AEAD encryption and decryption.
//!
//! [`FrameCryptor`] encrypts outgoing audio frames (Opus payloads) into
//! SFrame-style envelopes. [`FrameDecryptor`] decrypts received envelopes
//! back to plaintext Opus data.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};

use crate::{HEADER_SIZE, OVERHEAD};

/// Encrypts audio frames with AES-256-GCM.
///
/// Each `FrameCryptor` is associated with a single key and key_id, and
/// maintains a monotonic counter to ensure nonce uniqueness.
pub struct FrameCryptor {
    cipher: Aes256Gcm,
    key_id: u8,
    counter: u32,
}

impl FrameCryptor {
    /// Create a new encryptor with the given 256-bit key and key ID.
    ///
    /// The key_id identifies this sender/key epoch in the envelope header,
    /// allowing receivers to select the correct decryption key.
    pub fn new(key: &[u8; 32], key_id: u8) -> Self {
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
        Self {
            cipher,
            key_id,
            counter: 0,
        }
    }

    /// Encrypt a plaintext frame (e.g., Opus-encoded audio).
    ///
    /// Returns the full envelope: `[key_id(1)] [counter(4 BE)] [ciphertext+tag]`.
    ///
    /// The header (key_id + counter) is included as AAD (additional authenticated
    /// data) so it is integrity-protected but not encrypted.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let nonce = self.make_nonce();
        let header = self.make_header();

        // Encrypt with the header as AAD.
        let ciphertext = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &header,
                },
            )
            .expect("AES-256-GCM encryption should not fail");

        // Build envelope: header + ciphertext (which includes the GCM tag).
        let mut envelope = Vec::with_capacity(HEADER_SIZE + ciphertext.len());
        envelope.extend_from_slice(&header);
        envelope.extend_from_slice(&ciphertext);

        // Advance counter (wraps at u32::MAX — in practice, at 50 fps this
        // is ~2.7 years before wrap, and keys will rotate long before then).
        self.counter = self.counter.wrapping_add(1);

        envelope
    }

    /// Current counter value (for diagnostics / testing).
    pub fn counter(&self) -> u32 {
        self.counter
    }

    /// Key ID for this encryptor.
    pub fn key_id(&self) -> u8 {
        self.key_id
    }

    fn make_nonce(&self) -> Nonce<aes_gcm::aead::consts::U12> {
        let mut nonce_bytes = [0u8; 12];
        // Nonce layout: [0,0,0,0,0,0,0, key_id, counter_be(4 bytes)]
        nonce_bytes[7] = self.key_id;
        nonce_bytes[8..12].copy_from_slice(&self.counter.to_be_bytes());
        *Nonce::<aes_gcm::aead::consts::U12>::from_slice(&nonce_bytes)
    }

    fn make_header(&self) -> [u8; HEADER_SIZE] {
        let mut header = [0u8; HEADER_SIZE];
        header[0] = self.key_id;
        header[1..5].copy_from_slice(&self.counter.to_be_bytes());
        header
    }
}

/// Decrypts audio frames encrypted with AES-256-GCM.
///
/// A `FrameDecryptor` holds a single key. In Phase 7, this will be extended
/// to support multiple keys (keyed by key_id) for rekey transitions.
pub struct FrameDecryptor {
    cipher: Aes256Gcm,
}

impl FrameDecryptor {
    /// Create a new decryptor with the given 256-bit key.
    pub fn new(key: &[u8; 32]) -> Self {
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
        Self { cipher }
    }

    /// Decrypt an envelope back to the original plaintext frame.
    ///
    /// Parses the header (key_id + counter), reconstructs the nonce, and
    /// verifies + decrypts the ciphertext.
    ///
    /// Returns `Err` if:
    /// - The envelope is too short (< OVERHEAD bytes)
    /// - The GCM authentication tag is invalid (wrong key or tampered data)
    pub fn decrypt(&self, envelope: &[u8]) -> anyhow::Result<Vec<u8>> {
        if envelope.len() < OVERHEAD {
            anyhow::bail!(
                "Envelope too short: {} bytes (minimum {})",
                envelope.len(),
                OVERHEAD
            );
        }

        let header = &envelope[..HEADER_SIZE];
        let key_id = header[0];
        let counter = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        let ciphertext_with_tag = &envelope[HEADER_SIZE..];

        let nonce = Self::make_nonce(key_id, counter);

        let plaintext = self
            .cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext_with_tag,
                    aad: header,
                },
            )
            .map_err(|_| anyhow::anyhow!("Decryption failed (wrong key or corrupted frame)"))?;

        Ok(plaintext)
    }

    /// Extract the key_id from an envelope without decrypting.
    ///
    /// Useful for selecting the correct key in multi-key scenarios (Phase 7).
    pub fn peek_key_id(envelope: &[u8]) -> Option<u8> {
        if envelope.len() >= HEADER_SIZE {
            Some(envelope[0])
        } else {
            None
        }
    }

    /// Extract the counter from an envelope without decrypting.
    pub fn peek_counter(envelope: &[u8]) -> Option<u32> {
        if envelope.len() >= HEADER_SIZE {
            Some(u32::from_be_bytes([
                envelope[1],
                envelope[2],
                envelope[3],
                envelope[4],
            ]))
        } else {
            None
        }
    }

    fn make_nonce(key_id: u8, counter: u32) -> Nonce<aes_gcm::aead::consts::U12> {
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[7] = key_id;
        nonce_bytes[8..12].copy_from_slice(&counter.to_be_bytes());
        *Nonce::<aes_gcm::aead::consts::U12>::from_slice(&nonce_bytes)
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> [u8; 32] {
        // Deterministic test key.
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        key
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 1);
        let decryptor = FrameDecryptor::new(&key);

        let plaintext = b"Hello, this is an Opus frame!";
        let envelope = encryptor.encrypt(plaintext);

        // Envelope should be larger by OVERHEAD.
        assert_eq!(envelope.len(), plaintext.len() + OVERHEAD);

        // Header should contain key_id=1 and counter=0.
        assert_eq!(envelope[0], 1);
        assert_eq!(&envelope[1..5], &0u32.to_be_bytes());

        let decrypted = decryptor.decrypt(&envelope).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn counter_increments() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 0);
        let decryptor = FrameDecryptor::new(&key);

        for i in 0u32..10 {
            let plaintext = format!("frame {}", i);
            let envelope = encryptor.encrypt(plaintext.as_bytes());

            // Counter in header should match.
            let counter = u32::from_be_bytes([envelope[1], envelope[2], envelope[3], envelope[4]]);
            assert_eq!(counter, i);

            let decrypted = decryptor.decrypt(&envelope).unwrap();
            assert_eq!(decrypted, plaintext.as_bytes());
        }

        assert_eq!(encryptor.counter(), 10);
    }

    #[test]
    fn wrong_key_fails() {
        let key1 = test_key();
        let mut key2 = [0u8; 32];
        key2[0] = 0xFF; // Different key.

        let mut encryptor = FrameCryptor::new(&key1, 0);
        let decryptor = FrameDecryptor::new(&key2);

        let envelope = encryptor.encrypt(b"secret audio");
        let result = decryptor.decrypt(&envelope);
        assert!(result.is_err());
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 0);
        let decryptor = FrameDecryptor::new(&key);

        let mut envelope = encryptor.encrypt(b"secret audio");

        // Flip a bit in the ciphertext.
        let mid = HEADER_SIZE + 1;
        envelope[mid] ^= 0x01;

        let result = decryptor.decrypt(&envelope);
        assert!(result.is_err());
    }

    #[test]
    fn tampered_header_fails() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 0);
        let decryptor = FrameDecryptor::new(&key);

        let mut envelope = encryptor.encrypt(b"secret audio");

        // Modify the key_id in the header (AAD tamper).
        envelope[0] = 99;

        let result = decryptor.decrypt(&envelope);
        assert!(result.is_err());
    }

    #[test]
    fn too_short_envelope_fails() {
        let key = test_key();
        let decryptor = FrameDecryptor::new(&key);

        // Envelope shorter than OVERHEAD.
        let result = decryptor.decrypt(&[0u8; 10]);
        assert!(result.is_err());
    }

    #[test]
    fn peek_key_id_and_counter() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 42);

        // Advance counter a few times.
        for _ in 0..5 {
            encryptor.encrypt(b"data");
        }

        let envelope = encryptor.encrypt(b"peek test");
        assert_eq!(FrameDecryptor::peek_key_id(&envelope), Some(42));
        assert_eq!(FrameDecryptor::peek_counter(&envelope), Some(5));
    }

    #[test]
    fn different_key_ids_produce_different_ciphertext() {
        let key = test_key();
        let mut enc1 = FrameCryptor::new(&key, 1);
        let mut enc2 = FrameCryptor::new(&key, 2);

        let plaintext = b"same plaintext";
        let envelope1 = enc1.encrypt(plaintext);
        let envelope2 = enc2.encrypt(plaintext);

        // Different key_ids → different nonces → different ciphertext.
        assert_ne!(envelope1, envelope2);

        // But both decrypt correctly.
        let dec = FrameDecryptor::new(&key);
        assert_eq!(dec.decrypt(&envelope1).unwrap(), plaintext);
        assert_eq!(dec.decrypt(&envelope2).unwrap(), plaintext);
    }

    #[test]
    fn realistic_opus_frame_sizes() {
        let key = test_key();
        let mut encryptor = FrameCryptor::new(&key, 0);
        let decryptor = FrameDecryptor::new(&key);

        // Typical Opus voice frame sizes (20ms at various bitrates).
        for size in [40, 60, 80, 100, 120, 160] {
            let plaintext = vec![0xAB_u8; size];
            let envelope = encryptor.encrypt(&plaintext);
            assert_eq!(envelope.len(), size + OVERHEAD);

            let decrypted = decryptor.decrypt(&envelope).unwrap();
            assert_eq!(decrypted, plaintext);
        }
    }
}
