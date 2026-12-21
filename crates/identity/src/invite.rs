//! Invite tokens: self-contained, signed, expiring bearer tokens.

use crate::channel::ChannelEntry;
use crate::delegation::AdminDelegation;
use crate::keypair::Keypair;
use crate::permissions::Permissions;
use crate::revocation::RevocationNotice;
use crate::serde_helpers::{hex_32, hex_64, hex_8};
use crate::storage::RendezvousHint;
use anyhow::{ensure, Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A signed invite token containing everything a new member needs to find
/// and join the group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteToken {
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

impl InviteToken {
    fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(b"rip-disc-invite-v1");
        buf.extend_from_slice(&self.group_pk);
        buf.extend_from_slice(self.group_name.as_bytes());
        for ch in &self.channels {
            buf.extend_from_slice(ch.name.as_bytes());
            buf.extend_from_slice(&ch.id);
        }
        buf.extend_from_slice(&self.permissions.bits().to_le_bytes());
        buf.extend_from_slice(&self.expires_at.to_le_bytes());
        buf.extend_from_slice(&self.nonce);
        buf.extend_from_slice(self.rendezvous.server_url.as_bytes());
        buf.extend_from_slice(self.rendezvous.server_token.as_bytes());
        buf.extend_from_slice(&self.issuer_pk);
        buf
    }

    pub fn is_expired(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        now > self.expires_at
    }
}

const B64_URL: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    base64::engine::GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);

/// Create a signed invite token. Returns the `rip-disc://join/<token>` URI.
pub fn create_invite(
    signer: &Keypair,
    group_pk: [u8; 32],
    group_name: &str,
    channels: &[ChannelEntry],
    permissions: Permissions,
    rendezvous: &RendezvousHint,
    expires_in_secs: u64,
) -> Result<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut nonce = [0u8; 8];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut nonce);

    let mut token = InviteToken {
        group_pk,
        group_name: group_name.to_string(),
        channels: channels.to_vec(),
        permissions,
        expires_at: now + expires_in_secs,
        nonce,
        rendezvous: rendezvous.clone(),
        issuer_pk: signer.public_key(),
        signature: [0u8; 64],
    };
    token.signature = signer.sign(&token.signable_bytes());

    let json = serde_json::to_vec(&token).context("serializing invite")?;
    let encoded = B64_URL.encode(&json);
    Ok(format!("rip-disc://join/{}", encoded))
}

/// Parse an invite URI back into an `InviteToken`.
pub fn parse_invite(uri: &str) -> Result<InviteToken> {
    let token_str = uri
        .strip_prefix("rip-disc://join/")
        .context("invalid invite URI scheme")?;
    let json = B64_URL.decode(token_str).context("invalid base64url")?;
    let token: InviteToken = serde_json::from_slice(&json).context("invalid invite JSON")?;
    Ok(token)
}

/// Verify an invite token signed by the group owner.
pub fn verify_invite(token: &InviteToken) -> Result<()> {
    ensure!(!token.is_expired(), "invite has expired");
    ensure!(
        token.issuer_pk == token.group_pk,
        "issuer is not the group owner"
    );
    ensure!(
        Keypair::verify(&token.group_pk, &token.signable_bytes(), &token.signature),
        "invite signature invalid"
    );
    Ok(())
}

/// Structural-only check for invite tokens where the delegation cert is not
/// yet available (e.g., during initial parse before connecting to the group).
///
/// Verifies:
/// 1. Token has not expired.
/// 2. The signature is valid under `issuer_pk` (proves token integrity).
///
/// **Does NOT verify the delegation chain.** Call [`verify_invite_delegated`]
/// with the admin's delegation cert to establish full trust.
pub fn verify_invite_signature_only(token: &InviteToken) -> Result<()> {
    ensure!(!token.is_expired(), "invite has expired");
    ensure!(
        Keypair::verify(&token.issuer_pk, &token.signable_bytes(), &token.signature),
        "invite signature invalid"
    );
    Ok(())
}

/// Verify an invite token signed by a delegated admin.
///
/// Requires the caller to supply the admin's `AdminDelegation` certificate
/// and the current revocation list. The full verification chain is:
/// 1. Token has not expired.
/// 2. `delegation` is valid against the token's `group_pk` and the admin is not revoked.
/// 3. The delegation's `delegate_pk` matches the token's `issuer_pk`.
/// 4. Invite signature is valid under `issuer_pk`.
pub fn verify_invite_delegated(
    token: &InviteToken,
    delegation: &AdminDelegation,
    revocations: &[RevocationNotice],
) -> Result<()> {
    ensure!(!token.is_expired(), "invite has expired");
    crate::delegation::verify_delegation(delegation, &token.group_pk, revocations)?;
    ensure!(
        delegation.delegate_pk == token.issuer_pk,
        "delegation delegate does not match invite issuer"
    );
    ensure!(
        Keypair::verify(&token.issuer_pk, &token.signable_bytes(), &token.signature),
        "invite signature invalid"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint() -> RendezvousHint {
        RendezvousHint {
            server_url: "wss://example.com".into(),
            server_token: "tok".into(),
        }
    }

    #[test]
    fn create_parse_verify_roundtrip() {
        let owner = Keypair::generate();
        let group_pk = owner.public_key();
        let channels = vec![ChannelEntry {
            name: "general".into(),
            id: crate::channel::derive_channel_id(&group_pk, "general"),
        }];

        let uri = create_invite(
            &owner,
            group_pk,
            "Test",
            &channels,
            Permissions::ROLE_MEMBER,
            &hint(),
            3600,
        )
        .unwrap();

        assert!(uri.starts_with("rip-disc://join/"));

        let token = parse_invite(&uri).unwrap();
        assert_eq!(token.group_name, "Test");
        assert_eq!(token.channels.len(), 1);

        assert!(verify_invite(&token).is_ok());
    }

    #[test]
    fn expired_invite_rejected() {
        let owner = Keypair::generate();
        let group_pk = owner.public_key();

        let uri = create_invite(
            &owner,
            group_pk,
            "Test",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            0,
        )
        .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(1100));

        let token = parse_invite(&uri).unwrap();
        assert!(verify_invite(&token).is_err());
    }

    #[test]
    fn tampered_invite_rejected() {
        let owner = Keypair::generate();
        let group_pk = owner.public_key();

        let uri = create_invite(
            &owner,
            group_pk,
            "Test",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            3600,
        )
        .unwrap();

        let mut token = parse_invite(&uri).unwrap();
        token.permissions = Permissions::ROLE_OWNER;
        assert!(verify_invite(&token).is_err());
    }

    #[test]
    fn delegated_invite_valid() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            crate::permissions::Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let uri = create_invite(
            &admin,
            group_pk,
            "Test",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            3600,
        )
        .unwrap();

        let token = parse_invite(&uri).unwrap();
        assert!(verify_invite_delegated(&token, &deleg, &[]).is_ok());
    }

    #[test]
    fn delegated_invite_rejects_unrelated_keypair() {
        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let rogue = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        // Rogue creates an invite, claiming to be an admin for this group.
        let uri = create_invite(
            &rogue,
            group_pk,
            "Evil",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            3600,
        )
        .unwrap();

        let token = parse_invite(&uri).unwrap();
        assert!(
            verify_invite_delegated(&token, &deleg, &[]).is_err(),
            "invite from non-delegated keypair must be rejected"
        );
    }

    #[test]
    fn delegated_invite_rejects_revoked_admin() {
        use crate::revocation::create_revocation;

        let owner = Keypair::generate();
        let admin = Keypair::generate();
        let group_pk = owner.public_key();

        let deleg = crate::delegation::create_delegation(
            &owner,
            group_pk,
            admin.public_key(),
            Permissions::ROLE_ADMIN,
            None,
        )
        .unwrap();

        let uri = create_invite(
            &admin,
            group_pk,
            "Test",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            3600,
        )
        .unwrap();

        let notice = create_revocation(&owner, group_pk, admin.public_key(), "removed").unwrap();
        let token = parse_invite(&uri).unwrap();
        assert!(
            verify_invite_delegated(&token, &deleg, &[notice]).is_err(),
            "invite from revoked admin must be rejected"
        );
    }

    #[test]
    fn invalid_uri_rejected() {
        assert!(parse_invite("https://evil.com/join/abc").is_err());
    }

    #[test]
    fn base64url_no_padding() {
        let owner = Keypair::generate();
        let uri = create_invite(
            &owner,
            owner.public_key(),
            "T",
            &[],
            Permissions::ROLE_MEMBER,
            &hint(),
            60,
        )
        .unwrap();
        let token_part = uri.strip_prefix("rip-disc://join/").unwrap();
        assert!(
            !token_part.contains('='),
            "base64url should not have padding"
        );
    }
}
