//! Revocation notices: signed proof that a member has been removed.

use crate::keypair::Keypair;
use crate::serde_helpers::{hex_32, hex_64};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A signed notice that a member's credential is revoked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevocationNotice {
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

impl RevocationNotice {
    fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"rip-disc-revocation-v1");
        buf.extend_from_slice(&self.group_pk);
        buf.extend_from_slice(&self.revoked_pk);
        buf.extend_from_slice(self.reason.as_bytes());
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        buf.extend_from_slice(&self.issuer_pk);
        buf
    }
}

/// Create a signed revocation notice.
pub fn create_revocation(
    signer: &Keypair,
    group_pk: [u8; 32],
    revoked_pk: [u8; 32],
    reason: &str,
) -> Result<RevocationNotice> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut notice = RevocationNotice {
        group_pk,
        revoked_pk,
        reason: reason.to_string(),
        timestamp,
        issuer_pk: signer.public_key(),
        signature: [0u8; 64],
    };
    notice.signature = signer.sign(&notice.signable_bytes());
    Ok(notice)
}

/// Verify a revocation notice against the group public key (owner-issued).
///
/// Enforces three properties:
/// 1. The notice targets the correct group.
/// 2. The issuer IS the group owner (`issuer_pk == group_pk`), preventing any
///    third-party keypair from issuing a valid revocation.
/// 3. The signature is valid under the issuer's key.
pub fn verify_revocation(notice: &RevocationNotice, group_pk: &[u8; 32]) -> Result<()> {
    ensure!(notice.group_pk == *group_pk, "revocation group_pk mismatch");
    ensure!(
        notice.issuer_pk == *group_pk,
        "revocation issuer is not the group owner"
    );
    ensure!(
        Keypair::verify(
            &notice.issuer_pk,
            &notice.signable_bytes(),
            &notice.signature
        ),
        "revocation signature invalid"
    );
    Ok(())
}

/// Check whether a public key appears in a list of revocation notices.
pub fn is_revoked(pk: &[u8; 32], revocations: &[RevocationNotice]) -> bool {
    revocations.iter().any(|r| r.revoked_pk == *pk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_verify_roundtrip() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let group_pk = owner.public_key();

        let notice =
            create_revocation(&owner, group_pk, target.public_key(), "rule violation").unwrap();

        assert!(verify_revocation(&notice, &group_pk).is_ok());
    }

    #[test]
    fn verify_rejects_tampered() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let group_pk = owner.public_key();

        let mut notice =
            create_revocation(&owner, group_pk, target.public_key(), "reason").unwrap();
        notice.reason = "forged reason".to_string();

        assert!(verify_revocation(&notice, &group_pk).is_err());
    }

    #[test]
    fn is_revoked_check() {
        let owner = Keypair::generate();
        let a = Keypair::generate();
        let b = Keypair::generate();
        let group_pk = owner.public_key();

        let notice = create_revocation(&owner, group_pk, a.public_key(), "kicked").unwrap();

        let revocations = vec![notice];
        assert!(is_revoked(&a.public_key(), &revocations));
        assert!(!is_revoked(&b.public_key(), &revocations));
    }

    #[test]
    fn non_owner_cannot_revoke() {
        let owner = Keypair::generate();
        let attacker = Keypair::generate();
        let target = Keypair::generate();
        let group_pk = owner.public_key();

        // Attacker signs a notice under their own key — must be rejected.
        let notice = create_revocation(&attacker, group_pk, target.public_key(), "fake").unwrap();

        assert!(
            verify_revocation(&notice, &group_pk).is_err(),
            "non-owner revocation must be rejected"
        );
    }

    #[test]
    fn serialization_roundtrip() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let notice =
            create_revocation(&owner, owner.public_key(), target.public_key(), "test").unwrap();

        let json = serde_json::to_string(&notice).unwrap();
        let restored: RevocationNotice = serde_json::from_str(&json).unwrap();
        assert_eq!(notice.revoked_pk, restored.revoked_pk);
        assert_eq!(notice.signature, restored.signature);
    }
}
