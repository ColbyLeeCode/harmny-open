//! Admin delegation certificates: owner grants admin authority.

use crate::keypair::Keypair;
use crate::permissions::Permissions;
use crate::revocation::{is_revoked, RevocationNotice};
use crate::serde_helpers::{hex_32, hex_64};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A certificate proving that the group owner delegated admin powers to
/// `delegate_pk`. Limits the maximum permissions the admin can grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminDelegation {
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

impl From<crate::storage::StoredDelegation> for AdminDelegation {
    fn from(sd: crate::storage::StoredDelegation) -> Self {
        Self {
            group_pk: sd.group_pk,
            delegate_pk: sd.delegate_pk,
            permissions_grantable: sd.permissions_grantable,
            expires_at: sd.expires_at,
            issued_at: sd.issued_at,
            signature: sd.signature,
        }
    }
}

impl AdminDelegation {
    fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(96);
        buf.extend_from_slice(b"rip-disc-delegation-v1");
        buf.extend_from_slice(&self.group_pk);
        buf.extend_from_slice(&self.delegate_pk);
        buf.extend_from_slice(&self.permissions_grantable.bits().to_le_bytes());
        if let Some(exp) = self.expires_at {
            buf.extend_from_slice(&exp.to_le_bytes());
        } else {
            buf.extend_from_slice(&0u64.to_le_bytes());
        }
        buf.extend_from_slice(&self.issued_at.to_le_bytes());
        buf
    }

    /// Check whether this delegation has expired relative to `now_secs`.
    pub fn is_expired(&self, now_secs: u64) -> bool {
        self.expires_at.is_some_and(|exp| now_secs > exp)
    }
}

/// Create a delegation certificate signed by the group owner.
pub fn create_delegation(
    owner_keypair: &Keypair,
    group_pk: [u8; 32],
    delegate_pk: [u8; 32],
    permissions_grantable: Permissions,
    expires_at: Option<u64>,
) -> Result<AdminDelegation> {
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut deleg = AdminDelegation {
        group_pk,
        delegate_pk,
        permissions_grantable,
        expires_at,
        issued_at,
        signature: [0u8; 64],
    };
    deleg.signature = owner_keypair.sign(&deleg.signable_bytes());
    Ok(deleg)
}

/// Verify a delegation certificate against the group public key.
///
/// Checks (in order):
/// 1. `group_pk` field matches the caller's expected group.
/// 2. Signature is valid under the group owner key.
/// 3. Delegation has not expired.
/// 4. The delegate has not been revoked — a revoked admin's existing delegation
///    certificate must not grant any further authority.
pub fn verify_delegation(
    deleg: &AdminDelegation,
    group_pk: &[u8; 32],
    revocations: &[RevocationNotice],
) -> Result<()> {
    ensure!(deleg.group_pk == *group_pk, "delegation group_pk mismatch");
    ensure!(
        Keypair::verify(group_pk, &deleg.signable_bytes(), &deleg.signature),
        "delegation signature invalid"
    );
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ensure!(!deleg.is_expired(now), "delegation has expired");
    ensure!(
        !is_revoked(&deleg.delegate_pk, revocations),
        "delegating admin has been revoked"
    );
    Ok(())
}

/// Verify that a credential issued by an admin doesn't exceed the
/// admin's delegation ceiling.
pub fn verify_permission_ceiling(
    credential_perms: Permissions,
    delegation: &AdminDelegation,
) -> Result<()> {
    ensure!(
        delegation.permissions_grantable.contains(credential_perms),
        "credential permissions ({:?}) exceed delegation ceiling ({:?})",
        credential_perms,
        delegation.permissions_grantable
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_verify_roundtrip() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        assert!(verify_delegation(&deleg, &group_pk, &[]).is_ok());
    }

    #[test]
    fn verify_rejects_wrong_group() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let wrong = Keypair::generate();

        let deleg = create_delegation(
            &owner,
            owner.public_key(),
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        assert!(verify_delegation(&deleg, &wrong.public_key(), &[]).is_err());
    }

    #[test]
    fn verify_rejects_expired() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            Some(1),
        )
        .unwrap();

        assert!(verify_delegation(&deleg, &group_pk, &[]).is_err());
    }

    #[test]
    fn verify_rejects_revoked_admin() {
        use crate::revocation::create_revocation;

        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let notice = create_revocation(&owner, group_pk, admin.public_key(), "removed").unwrap();
        assert!(
            verify_delegation(&deleg, &group_pk, &[notice]).is_err(),
            "revoked admin's delegation must be rejected"
        );
    }

    #[test]
    fn permission_ceiling_enforced() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();

        let deleg = create_delegation(
            &owner,
            owner.public_key(),
            admin.public_key(),
            Permissions::ROLE_MEMBER,
            None,
        )
        .unwrap();

        assert!(verify_permission_ceiling(Permissions::ROLE_MEMBER, &deleg).is_ok());
        assert!(verify_permission_ceiling(Permissions::ROLE_ADMIN, &deleg).is_err());
    }

    #[test]
    fn is_expired_logic() {
        let d = AdminDelegation {
            group_pk: [0; 32],
            delegate_pk: [0; 32],
            permissions_grantable: Permissions::ROLE_ADMIN,
            expires_at: Some(1000),
            issued_at: 0,
            signature: [0; 64],
        };
        assert!(!d.is_expired(999));
        assert!(!d.is_expired(1000));
        assert!(d.is_expired(1001));

        let no_exp = AdminDelegation {
            expires_at: None,
            ..d
        };
        assert!(!no_exp.is_expired(u64::MAX));
    }

    #[test]
    fn serialization_roundtrip() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let deleg = create_delegation(
            &owner,
            owner.public_key(),
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            Some(9999999999),
        )
        .unwrap();

        let json = serde_json::to_string(&deleg).unwrap();
        let restored: AdminDelegation = serde_json::from_str(&json).unwrap();
        assert_eq!(deleg.group_pk, restored.group_pk);
        assert_eq!(deleg.delegate_pk, restored.delegate_pk);
        assert_eq!(deleg.signature, restored.signature);
    }
}
