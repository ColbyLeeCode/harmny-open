//! Role assignments: signed permission changes for group members.

use crate::keypair::Keypair;
use crate::permissions::Permissions;
use crate::serde_helpers::{hex_32, hex_64};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A signed role change for a group member.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleAssignment {
    #[serde(with = "hex_32")]
    pub group_pk: [u8; 32],
    #[serde(with = "hex_32")]
    pub target_pk: [u8; 32],
    pub new_permissions: Permissions,
    pub issued_at: u64,
    #[serde(with = "hex_32")]
    pub issuer_pk: [u8; 32],
    #[serde(with = "hex_64")]
    pub signature: [u8; 64],
}

impl RoleAssignment {
    fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"rip-disc-role-v1");
        buf.extend_from_slice(&self.group_pk);
        buf.extend_from_slice(&self.target_pk);
        buf.extend_from_slice(&self.new_permissions.bits().to_le_bytes());
        buf.extend_from_slice(&self.issued_at.to_le_bytes());
        buf.extend_from_slice(&self.issuer_pk);
        buf
    }
}

/// Create a signed role assignment.
pub fn create_role_assignment(
    signer: &Keypair,
    group_pk: [u8; 32],
    target_pk: [u8; 32],
    new_permissions: Permissions,
) -> Result<RoleAssignment> {
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut assignment = RoleAssignment {
        group_pk,
        target_pk,
        new_permissions,
        issued_at,
        issuer_pk: signer.public_key(),
        signature: [0u8; 64],
    };
    assignment.signature = signer.sign(&assignment.signable_bytes());
    Ok(assignment)
}

/// Verify a role assignment signature.
pub fn verify_role_assignment(assignment: &RoleAssignment, group_pk: &[u8; 32]) -> Result<()> {
    ensure!(
        assignment.group_pk == *group_pk,
        "role assignment group_pk mismatch"
    );
    ensure!(
        Keypair::verify(
            &assignment.issuer_pk,
            &assignment.signable_bytes(),
            &assignment.signature
        ),
        "role assignment signature invalid"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_verify_roundtrip() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let group_pk = owner.public_key();

        let assignment = create_role_assignment(
            &owner,
            group_pk,
            target.public_key(),
            Permissions::ROLE_MODERATOR,
        )
        .unwrap();

        assert!(verify_role_assignment(&assignment, &group_pk).is_ok());
    }

    #[test]
    fn verify_rejects_tampered() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let group_pk = owner.public_key();

        let mut assignment = create_role_assignment(
            &owner,
            group_pk,
            target.public_key(),
            Permissions::ROLE_MODERATOR,
        )
        .unwrap();
        assignment.new_permissions = Permissions::ROLE_OWNER;

        assert!(verify_role_assignment(&assignment, &group_pk).is_err());
    }

    #[test]
    fn serialization_roundtrip() {
        let owner = Keypair::generate();
        let target = Keypair::generate();
        let assignment = create_role_assignment(
            &owner,
            owner.public_key(),
            target.public_key(),
            Permissions::ROLE_ADMIN,
        )
        .unwrap();

        let json = serde_json::to_string(&assignment).unwrap();
        let restored: RoleAssignment = serde_json::from_str(&json).unwrap();
        assert_eq!(assignment.target_pk, restored.target_pk);
        assert_eq!(assignment.signature, restored.signature);
    }
}
