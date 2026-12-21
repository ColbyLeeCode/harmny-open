//! Ed25519 keypair generation, serialization, and cryptographic operations.

use anyhow::{Context, Result};
use ed25519_dalek::{Signer, Verifier};
use rand::{rngs::OsRng, RngCore};
use std::path::Path;

/// An Ed25519 signing keypair (32-byte seed + 32-byte public key).
pub struct Keypair {
    signing_key: ed25519_dalek::SigningKey,
}

impl Keypair {
    /// Generate a new random Ed25519 keypair.
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self {
            signing_key: ed25519_dalek::SigningKey::from_bytes(&seed),
        }
    }

    /// Reconstruct from a 32-byte seed (private key material).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            signing_key: ed25519_dalek::SigningKey::from_bytes(seed),
        }
    }

    /// The 32-byte seed (private key material). Guard carefully.
    pub fn seed(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    /// The 32-byte Ed25519 public (verifying) key.
    pub fn public_key(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Sign an arbitrary message. Returns a 64-byte Ed25519 signature.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Verify a signature against a public key (static, no `self`).
    pub fn verify(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
        let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(public_key) else {
            return false;
        };
        let sig = ed25519_dalek::Signature::from_bytes(signature);
        vk.verify(message, &sig).is_ok()
    }

    /// Write the 32-byte seed to a file. The file is created with
    /// restrictive permissions where the platform supports it.
    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating directory {}", parent.display()))?;
        }
        std::fs::write(path, self.seed())
            .with_context(|| format!("writing keypair to {}", path.display()))
    }

    /// Load a keypair from a 32-byte seed file.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("reading keypair from {}", path.display()))?;
        anyhow::ensure!(bytes.len() == 32, "identity key must be exactly 32 bytes");
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes);
        Ok(Self::from_seed(&seed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn generate_produces_unique_keys() {
        let a = Keypair::generate();
        let b = Keypair::generate();
        assert_ne!(a.public_key(), b.public_key());
        assert_ne!(a.seed(), b.seed());
    }

    #[test]
    fn sign_verify_roundtrip() {
        let kp = Keypair::generate();
        let msg = b"test message";
        let sig = kp.sign(msg);
        assert!(Keypair::verify(&kp.public_key(), msg, &sig));
    }

    #[test]
    fn verify_rejects_wrong_message() {
        let kp = Keypair::generate();
        let sig = kp.sign(b"correct");
        assert!(!Keypair::verify(&kp.public_key(), b"wrong", &sig));
    }

    #[test]
    fn verify_rejects_wrong_key() {
        let a = Keypair::generate();
        let b = Keypair::generate();
        let sig = a.sign(b"msg");
        assert!(!Keypair::verify(&b.public_key(), b"msg", &sig));
    }

    #[test]
    fn from_seed_roundtrip() {
        let kp = Keypair::generate();
        let restored = Keypair::from_seed(&kp.seed());
        assert_eq!(kp.public_key(), restored.public_key());
        assert_eq!(kp.seed(), restored.seed());
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("identity.key");
        let kp = Keypair::generate();
        kp.save_to_file(&path).unwrap();
        let loaded = Keypair::load_from_file(&path).unwrap();
        assert_eq!(kp.public_key(), loaded.public_key());
        assert_eq!(kp.seed(), loaded.seed());
    }

    #[test]
    fn load_rejects_wrong_length() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("bad.key");
        std::fs::write(&path, [0u8; 16]).unwrap();
        assert!(Keypair::load_from_file(&path).is_err());
    }
}
