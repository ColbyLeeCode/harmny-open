//! Membership credentials: signed proof that a user belongs to a group.

use crate::keypair::Keypair;
use crate::permissions::Permissions;
use crate::revocation::{is_revoked, RevocationNotice};
use crate::serde_helpers::{hex_32, hex_64};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A signed membership credential binding a member's public key to a group
/// with a specific set of permissions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberCredential {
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

impl From<crate::storage::StoredCredential> for MemberCredential {
    fn from(sc: crate::storage::StoredCredential) -> Self {
        Self {
            group_pk: sc.group_pk,
            member_pk: sc.member_pk,
            display_name: sc.display_name,
            permissions: sc.permissions,
            issued_at: sc.issued_at,
            issuer_pk: sc.issuer_pk,
            signature: sc.signature,
        }
    }
}

impl MemberCredential {
    /// Build the canonical byte sequence that is signed.
    fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"rip-disc-credential-v1");
        buf.extend_from_slice(&self.group_pk);
        buf.extend_from_slice(&self.member_pk);
        buf.extend_from_slice(self.display_name.as_bytes());
        buf.extend_from_slice(&self.permissions.bits().to_le_bytes());
        buf.extend_from_slice(&self.issued_at.to_le_bytes());
        buf.extend_from_slice(&self.issuer_pk);
        buf
    }
}

/// Issue a credential signed by the group owner's key.
pub fn issue_credential(
    owner_keypair: &Keypair,
    group_pk: [u8; 32],
    member_pk: [u8; 32],
    display_name: &str,
    permissions: Permissions,
) -> Result<MemberCredential> {
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut cred = MemberCredential {
        group_pk,
        member_pk,
        display_name: display_name.to_string(),
        permissions,
        issued_at,
        issuer_pk: owner_keypair.public_key(),
        signature: [0u8; 64],
    };
    cred.signature = owner_keypair.sign(&cred.signable_bytes());
    Ok(cred)
}

/// Issue a credential signed by a delegated admin.
pub fn issue_credential_delegated(
    admin_keypair: &Keypair,
    group_pk: [u8; 32],
    member_pk: [u8; 32],
    display_name: &str,
    permissions: Permissions,
) -> Result<MemberCredential> {
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut cred = MemberCredential {
        group_pk,
        member_pk,
        display_name: display_name.to_string(),
        permissions,
        issued_at,
        issuer_pk: admin_keypair.public_key(),
        signature: [0u8; 64],
    };
    cred.signature = admin_keypair.sign(&cred.signable_bytes());
    Ok(cred)
}

/// Verify a credential issued directly by the group owner.
pub fn verify_credential(cred: &MemberCredential, group_pk: &[u8; 32]) -> Result<()> {
    ensure!(cred.group_pk == *group_pk, "credential group_pk mismatch");
    ensure!(cred.issuer_pk == *group_pk, "issuer is not the group owner");
    ensure!(
        Keypair::verify(group_pk, &cred.signable_bytes(), &cred.signature),
        "credential signature invalid"
    );
    Ok(())
}

/// Verify a credential issued by a delegated admin.
///
/// In addition to checking the signature, confirms the admin-issuer has not
/// been revoked. Call via [`verify_credential_chain`] for full chain trust.
pub fn verify_credential_delegated(
    cred: &MemberCredential,
    group_pk: &[u8; 32],
    revocations: &[RevocationNotice],
) -> Result<()> {
    ensure!(cred.group_pk == *group_pk, "credential group_pk mismatch");
    ensure!(
        !is_revoked(&cred.issuer_pk, revocations),
        "credential issuer has been revoked"
    );
    ensure!(
        Keypair::verify(&cred.issuer_pk, &cred.signable_bytes(), &cred.signature),
        "credential signature invalid"
    );
    Ok(())
}

/// Verify a credential's full trust chain back to the group owner.
///
/// - **Chain length 1** (`issuer_pk == group_pk`): owner-signed, verified
///   directly against the group key.
/// - **Chain length 2** (`issuer_pk != group_pk`): requires an
///   `AdminDelegation` proving the owner authorized the issuer. Checks:
///   delegation signature, delegation expiry, admin revocation, issuer match,
///   credential issuer revocation, credential signature, and permission ceiling.
pub fn verify_credential_chain(
    cred: &MemberCredential,
    group_pk: &[u8; 32],
    delegation: Option<&crate::delegation::AdminDelegation>,
    revocations: &[RevocationNotice],
) -> Result<()> {
    ensure!(cred.group_pk == *group_pk, "credential group_pk mismatch");

    if cred.issuer_pk == *group_pk {
        return verify_credential(cred, group_pk);
    }

    let deleg = delegation.ok_or_else(|| {
        anyhow::anyhow!("credential issued by non-owner but no delegation provided")
    })?;

    crate::delegation::verify_delegation(deleg, group_pk, revocations)?;

    ensure!(
        deleg.delegate_pk == cred.issuer_pk,
        "delegation delegate_pk does not match credential issuer_pk"
    );

    verify_credential_delegated(cred, group_pk, revocations)?;

    crate::delegation::verify_permission_ceiling(cred.permissions, deleg)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_issue_verify_roundtrip() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let cred = issue_credential(
            &owner,
            group_pk,
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential(&cred, &group_pk).is_ok());
    }

    #[test]
    fn verify_rejects_tampered_name() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let mut cred = issue_credential(
            &owner,
            group_pk,
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();
        cred.display_name = "Evil".to_string();

        assert!(verify_credential(&cred, &group_pk).is_err());
    }

    #[test]
    fn verify_rejects_tampered_permissions() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let mut cred = issue_credential(
            &owner,
            group_pk,
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();
        cred.permissions = Permissions::ROLE_OWNER;

        assert!(verify_credential(&cred, &group_pk).is_err());
    }

    #[test]
    fn verify_rejects_wrong_group() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let wrong_group = Keypair::generate();

        let cred = issue_credential(
            &owner,
            owner.public_key(),
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential(&cred, &wrong_group.public_key()).is_err());
    }

    #[test]
    fn delegated_issue_verify() {
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = [42u8; 32];

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential_delegated(&cred, &group_pk, &[]).is_ok());
    }

    #[test]
    fn delegated_verify_rejects_revoked_issuer() {
        use crate::revocation::create_revocation;

        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        let notice = create_revocation(&owner, group_pk, admin.public_key(), "removed").unwrap();
        assert!(
            verify_credential_delegated(&cred, &group_pk, &[notice]).is_err(),
            "credential from revoked admin must be rejected"
        );
    }

    #[test]
    fn serialization_roundtrip() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let cred = issue_credential(
            &owner,
            owner.public_key(),
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        let json = serde_json::to_string(&cred).unwrap();
        let restored: MemberCredential = serde_json::from_str(&json).unwrap();
        assert_eq!(cred.group_pk, restored.group_pk);
        assert_eq!(cred.member_pk, restored.member_pk);
        assert_eq!(cred.signature, restored.signature);
    }

    #[test]
    fn stored_credential_conversion_preserves_fields() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let cred = issue_credential(
            &owner,
            group_pk,
            member.public_key(),
            "Alice",
            Permissions::ROLE_MODERATOR,
        )
        .unwrap();

        let stored = crate::storage::StoredCredential {
            group_pk: cred.group_pk,
            member_pk: cred.member_pk,
            display_name: cred.display_name.clone(),
            permissions: cred.permissions,
            issued_at: cred.issued_at,
            issuer_pk: cred.issuer_pk,
            signature: cred.signature,
        };

        let restored = MemberCredential::from(stored);
        assert_eq!(restored.group_pk, cred.group_pk);
        assert_eq!(restored.member_pk, cred.member_pk);
        assert_eq!(restored.permissions, cred.permissions);
        assert_eq!(restored.signature, cred.signature);
        assert!(verify_credential(&restored, &group_pk).is_ok());
    }

    #[test]
    fn chain_verify_owner_signed() {
        let owner = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let cred = issue_credential(
            &owner,
            group_pk,
            member.public_key(),
            "Alice",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential_chain(&cred, &group_pk, None, &[]).is_ok());
    }

    #[test]
    fn chain_verify_admin_signed() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential_chain(&cred, &group_pk, Some(&deleg), &[]).is_ok());
    }

    #[test]
    fn chain_rejects_admin_signed_without_delegation() {
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = [42u8; 32];

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential_chain(&cred, &group_pk, None, &[]).is_err());
    }

    #[test]
    fn chain_rejects_wrong_delegate() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let rogue = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let cred = issue_credential_delegated(
            &rogue,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        assert!(verify_credential_chain(&cred, &group_pk, Some(&deleg), &[]).is_err());
    }

    #[test]
    fn chain_rejects_exceeding_ceiling() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_MEMBER,
            None,
        )
        .unwrap();

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_ADMIN,
        )
        .unwrap();

        assert!(verify_credential_chain(&cred, &group_pk, Some(&deleg), &[]).is_err());
    }

    #[test]
    fn chain_rejects_revoked_admin_credential() {
        use crate::revocation::create_revocation;

        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let member = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let cred = issue_credential_delegated(
            &admin,
            group_pk,
            member.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        let notice = create_revocation(&owner, group_pk, admin.public_key(), "removed").unwrap();
        assert!(
            verify_credential_chain(&cred, &group_pk, Some(&deleg), &[notice]).is_err(),
            "credential chain must fail when admin is revoked"
        );
    }

    #[test]
    fn peer_presented_credential_verifiable_offline() {
        let owner = Keypair::generate();
        let alice = Keypair::generate();
        let bob = Keypair::generate();
        let group_pk = owner.public_key();

        let alice_cred = issue_credential(
            &owner,
            group_pk,
            alice.public_key(),
            "Alice",
            Permissions::ROLE_ADMIN,
        )
        .unwrap();
        let bob_cred = issue_credential(
            &owner,
            group_pk,
            bob.public_key(),
            "Bob",
            Permissions::ROLE_MEMBER,
        )
        .unwrap();

        // Simulate: owner is offline, Alice and Bob exchange credentials.
        // Both can verify each other's credential against the group_pk.
        assert!(verify_credential(&alice_cred, &group_pk).is_ok());
        assert!(verify_credential(&bob_cred, &group_pk).is_ok());
        assert_eq!(alice_cred.member_pk, alice.public_key());
        assert_eq!(bob_cred.member_pk, bob.public_key());
    }
}
