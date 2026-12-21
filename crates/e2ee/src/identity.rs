//! Cryptographic identity: X25519 key agreement + Ed25519 signing.
//!
//! Each participant generates an [`Identity`] on session join. The X25519
//! public key is announced to peers for DH key agreement (sender key
//! wrapping). The Ed25519 key is used to sign key announcements, preventing
//! impersonation.

use ed25519_dalek::{Signer, Verifier};
use rand::{rngs::OsRng, RngCore};

/// A participant's cryptographic identity for a session.
///
/// Contains both an X25519 keypair (for Diffie-Hellman key agreement) and
/// an Ed25519 keypair (for signing key announcements).
pub struct Identity {
    /// X25519 static secret for DH.
    dh_secret: x25519_dalek::StaticSecret,
    /// X25519 public key (shared with peers).
    dh_public: x25519_dalek::PublicKey,
    /// Ed25519 signing key.
    signing_key: ed25519_dalek::SigningKey,
}

impl Identity {
    /// Generate a new random identity (both DH and signing keypairs).
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let mut dh_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut dh_bytes);
        let dh_secret = x25519_dalek::StaticSecret::from(dh_bytes);
        let dh_public = x25519_dalek::PublicKey::from(&dh_secret);
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);

        Self {
            dh_secret,
            dh_public,
            signing_key,
        }
    }

    /// X25519 public key bytes (for key agreement).
    pub fn dh_public_bytes(&self) -> [u8; 32] {
        *self.dh_public.as_bytes()
    }

    /// Ed25519 verifying (public) key bytes (for signature verification).
    pub fn signing_public_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Perform X25519 Diffie-Hellman with a peer's public key.
    ///
    /// Returns a 32-byte shared secret. Both sides compute the same value.
    pub fn dh_shared_secret(&self, peer_dh_public: &[u8; 32]) -> [u8; 32] {
        let peer_pub = x25519_dalek::PublicKey::from(*peer_dh_public);
        let shared = self.dh_secret.diffie_hellman(&peer_pub);
        *shared.as_bytes()
    }

    /// Sign a message with Ed25519.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let sig = self.signing_key.sign(message);
        sig.to_bytes()
    }

    /// Sign a KeyAnnounce payload: signs (dh_public_bytes || signing_public_bytes).
    ///
    /// This proves the sender owns the Ed25519 signing key AND that the
    /// DH public key was not substituted by a man-in-the-middle.
    pub fn sign_key_announce(&self) -> [u8; 64] {
        let msg = Self::key_announce_message(&self.dh_public_bytes(), &self.signing_public_bytes());
        self.sign(&msg)
    }

    /// Verify a KeyAnnounce signature from a peer.
    ///
    /// Returns `true` if the signature is valid for the given DH + signing
    /// public key pair. A MITM who substitutes the DH key cannot produce a
    /// valid signature (they don't have the corresponding Ed25519 private key).
    pub fn verify_key_announce(
        dh_public: &[u8; 32],
        signing_public: &[u8; 32],
        signature: &[u8; 64],
    ) -> bool {
        let msg = Self::key_announce_message(dh_public, signing_public);
        Self::verify(signing_public, &msg, signature)
    }

    /// Build the canonical message that is signed for KeyAnnounce.
    fn key_announce_message(dh_public: &[u8; 32], signing_public: &[u8; 32]) -> [u8; 64] {
        let mut msg = [0u8; 64];
        msg[..32].copy_from_slice(dh_public);
        msg[32..].copy_from_slice(signing_public);
        msg
    }

    /// Compute a human-readable "safety number" fingerprint for a pair of
    /// identities. Both sides compute the same value (order-independent).
    ///
    /// The safety number can be compared out-of-band (e.g. read aloud, QR
    /// code) to verify that no MITM substituted keys during the exchange.
    ///
    /// Format: 12 groups of 5 digits (60 digits total), like Signal.
    pub fn safety_number(our_signing_public: &[u8; 32], their_signing_public: &[u8; 32]) -> String {
        use sha2::{Digest, Sha256};

        // Sort keys so both sides produce the same fingerprint regardless
        // of who is "us" vs "them".
        let (first, second) = if our_signing_public < their_signing_public {
            (our_signing_public, their_signing_public)
        } else {
            (their_signing_public, our_signing_public)
        };

        // Hash: SHA-256(first_key || second_key), iterated 5200 times
        // (similar to Signal's approach).
        let mut hasher = Sha256::new();
        hasher.update(b"rip-disc-safety-number-v1");
        hasher.update(first);
        hasher.update(second);
        let mut hash = hasher.finalize();

        for _ in 0..5200 {
            let mut h = Sha256::new();
            h.update(hash);
            h.update(first);
            h.update(second);
            hash = h.finalize();
        }

        // Convert to 12 groups of 5-digit numbers (60 digits).
        let mut groups = Vec::with_capacity(12);
        for i in 0..12 {
            let offset = (i * 2) % 30; // wrap around the 32-byte hash
            let val = u16::from_be_bytes([hash[offset], hash[offset + 1]]) as u64;
            // Scale to 0..99999
            let num = (val * 100000 / 65536) as u32;
            groups.push(format!("{:05}", num));
        }

        groups.join(" ")
    }

    /// Verify an Ed25519 signature from a peer.
    pub fn verify(signing_public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
        let Ok(verifying_key) = ed25519_dalek::VerifyingKey::from_bytes(signing_public) else {
            return false;
        };
        let sig = ed25519_dalek::Signature::from_bytes(signature);
        verifying_key.verify(message, &sig).is_ok()
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dh_shared_secret_agreement() {
        let alice = Identity::generate();
        let bob = Identity::generate();

        let secret_ab = alice.dh_shared_secret(&bob.dh_public_bytes());
        let secret_ba = bob.dh_shared_secret(&alice.dh_public_bytes());

        assert_eq!(secret_ab, secret_ba, "DH shared secrets must match");
        assert_ne!(secret_ab, [0u8; 32], "Shared secret should not be zero");
    }

    #[test]
    fn sign_verify_roundtrip() {
        let identity = Identity::generate();
        let message = b"KeyAnnounce for participant 42";

        let signature = identity.sign(message);
        assert!(Identity::verify(
            &identity.signing_public_bytes(),
            message,
            &signature
        ));
    }

    #[test]
    fn verify_rejects_wrong_message() {
        let identity = Identity::generate();
        let signature = identity.sign(b"correct message");

        assert!(!Identity::verify(
            &identity.signing_public_bytes(),
            b"wrong message",
            &signature
        ));
    }

    #[test]
    fn verify_rejects_wrong_key() {
        let alice = Identity::generate();
        let bob = Identity::generate();

        let signature = alice.sign(b"alice's message");
        assert!(!Identity::verify(
            &bob.signing_public_bytes(),
            b"alice's message",
            &signature
        ));
    }

    #[test]
    fn different_identities_different_keys() {
        let a = Identity::generate();
        let b = Identity::generate();

        assert_ne!(a.dh_public_bytes(), b.dh_public_bytes());
        assert_ne!(a.signing_public_bytes(), b.signing_public_bytes());
    }

    #[test]
    fn sign_verify_key_announce() {
        let alice = Identity::generate();

        let sig = alice.sign_key_announce();

        assert!(Identity::verify_key_announce(
            &alice.dh_public_bytes(),
            &alice.signing_public_bytes(),
            &sig,
        ));
    }

    #[test]
    fn key_announce_rejects_substituted_dh_key() {
        let alice = Identity::generate();
        let mallory = Identity::generate();

        // Alice signs her own KeyAnnounce.
        let sig = alice.sign_key_announce();

        // MITM substitutes their DH key but keeps Alice's signing key.
        assert!(!Identity::verify_key_announce(
            &mallory.dh_public_bytes(),    // substituted DH key
            &alice.signing_public_bytes(), // original signing key
            &sig,                          // Alice's original signature
        ));
    }

    #[test]
    fn key_announce_rejects_different_signer() {
        let alice = Identity::generate();
        let mallory = Identity::generate();

        // Mallory signs a KeyAnnounce with Alice's DH key.
        // (Mallory can't forge Alice's signature.)
        let fake_msg = Identity::key_announce_message(
            &alice.dh_public_bytes(),
            &mallory.signing_public_bytes(),
        );
        let fake_sig = mallory.sign(&fake_msg);

        // Verify with Alice's signing key — should fail.
        assert!(!Identity::verify_key_announce(
            &alice.dh_public_bytes(),
            &alice.signing_public_bytes(),
            &fake_sig,
        ));
    }

    #[test]
    fn safety_number_is_symmetric() {
        let alice = Identity::generate();
        let bob = Identity::generate();

        let sn_ab =
            Identity::safety_number(&alice.signing_public_bytes(), &bob.signing_public_bytes());
        let sn_ba =
            Identity::safety_number(&bob.signing_public_bytes(), &alice.signing_public_bytes());

        assert_eq!(
            sn_ab, sn_ba,
            "Safety number must be the same regardless of order"
        );
    }

    #[test]
    fn safety_number_differs_for_different_pairs() {
        let a = Identity::generate();
        let b = Identity::generate();
        let c = Identity::generate();

        let sn_ab = Identity::safety_number(&a.signing_public_bytes(), &b.signing_public_bytes());
        let sn_ac = Identity::safety_number(&a.signing_public_bytes(), &c.signing_public_bytes());

        assert_ne!(
            sn_ab, sn_ac,
            "Different key pairs should produce different safety numbers"
        );
    }

    #[test]
    fn safety_number_format() {
        let a = Identity::generate();
        let b = Identity::generate();

        let sn = Identity::safety_number(&a.signing_public_bytes(), &b.signing_public_bytes());

        // Should be 12 groups of 5 digits separated by spaces.
        let groups: Vec<&str> = sn.split(' ').collect();
        assert_eq!(groups.len(), 12, "Safety number should have 12 groups");
        for group in &groups {
            assert_eq!(group.len(), 5, "Each group should be 5 digits");
            assert!(
                group.chars().all(|c| c.is_ascii_digit()),
                "Groups should be digits"
            );
        }
    }
}
