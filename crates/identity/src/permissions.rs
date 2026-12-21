//! Role-based permission system using bitflags.

bitflags::bitflags! {
    /// Permission flags that define what a member can do in a group.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Permissions: u16 {
        const SPEAK           = 1 << 0;
        const CREATE_INVITE   = 1 << 1;
        const KICK            = 1 << 2;
        const MANAGE_CHANNELS = 1 << 3;
        const ADMIN           = 1 << 4;
        const OWNER           = 1 << 5;
    }
}

impl serde::Serialize for Permissions {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bits().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Permissions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bits = u16::deserialize(deserializer)?;
        Permissions::from_bits(bits).ok_or_else(|| {
            serde::de::Error::custom(format!("invalid permission bits: {:#06x}", bits))
        })
    }
}

/// Pre-defined role aliases mapping to specific permission sets.
impl Permissions {
    pub const ROLE_OWNER: Self = Self::all();
    pub const ROLE_ADMIN: Self = Self::SPEAK
        .union(Self::CREATE_INVITE)
        .union(Self::KICK)
        .union(Self::MANAGE_CHANNELS)
        .union(Self::ADMIN);
    pub const ROLE_MODERATOR: Self = Self::SPEAK.union(Self::KICK);
    pub const ROLE_MEMBER: Self = Self::SPEAK;
    pub const ROLE_LISTENER: Self = Self::empty();

    pub fn role_name(self) -> &'static str {
        if self.contains(Self::OWNER) {
            "Owner"
        } else if self.contains(Self::ADMIN) {
            "Admin"
        } else if self == Self::ROLE_MODERATOR {
            "Moderator"
        } else if self.contains(Self::SPEAK) {
            "Member"
        } else {
            "Listener"
        }
    }
}

/// Actions that can be gated by permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Speak,
    CreateInvite,
    IssueCredential,
    KickMember,
    PromoteToModerator,
    PromoteToAdmin,
    DemoteAdmin,
    ManageChannels,
    RekeyGroup,
    TransferOwnership,
}

/// Check whether `actor_perms` is sufficient to perform `action` against
/// a target with `target_perms`. Returns `true` if allowed.
pub fn can_perform(
    actor_perms: Permissions,
    action: Action,
    target_perms: Option<Permissions>,
) -> bool {
    match action {
        Action::Speak => actor_perms.contains(Permissions::SPEAK),
        Action::CreateInvite => actor_perms.contains(Permissions::CREATE_INVITE),
        Action::ManageChannels => actor_perms.contains(Permissions::MANAGE_CHANNELS),
        Action::IssueCredential => actor_perms.contains(Permissions::ADMIN),

        Action::KickMember => {
            if !actor_perms.contains(Permissions::KICK) {
                return false;
            }
            let Some(tp) = target_perms else { return true };
            if tp.contains(Permissions::ADMIN) {
                actor_perms.contains(Permissions::OWNER)
            } else if tp == Permissions::ROLE_MODERATOR {
                actor_perms.contains(Permissions::ADMIN)
            } else {
                true
            }
        }

        Action::PromoteToModerator => actor_perms.contains(Permissions::ADMIN),
        Action::PromoteToAdmin => actor_perms.contains(Permissions::OWNER),
        Action::DemoteAdmin => actor_perms.contains(Permissions::OWNER),
        Action::RekeyGroup => actor_perms.contains(Permissions::OWNER),
        Action::TransferOwnership => actor_perms.contains(Permissions::OWNER),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_aliases_have_correct_bits() {
        assert_eq!(Permissions::ROLE_OWNER.bits(), 0x3F);
        assert_eq!(Permissions::ROLE_ADMIN.bits(), 0x1F);
        assert_eq!(Permissions::ROLE_MODERATOR.bits(), 0x05);
        assert_eq!(Permissions::ROLE_MEMBER.bits(), 0x01);
        assert_eq!(Permissions::ROLE_LISTENER.bits(), 0x00);
    }

    #[test]
    fn role_names() {
        assert_eq!(Permissions::ROLE_OWNER.role_name(), "Owner");
        assert_eq!(Permissions::ROLE_ADMIN.role_name(), "Admin");
        assert_eq!(Permissions::ROLE_MODERATOR.role_name(), "Moderator");
        assert_eq!(Permissions::ROLE_MEMBER.role_name(), "Member");
        assert_eq!(Permissions::ROLE_LISTENER.role_name(), "Listener");
    }

    #[test]
    fn owner_can_do_everything() {
        let owner = Permissions::ROLE_OWNER;
        for action in [
            Action::Speak,
            Action::CreateInvite,
            Action::IssueCredential,
            Action::ManageChannels,
            Action::RekeyGroup,
            Action::TransferOwnership,
            Action::PromoteToAdmin,
            Action::DemoteAdmin,
            Action::PromoteToModerator,
        ] {
            assert!(
                can_perform(owner, action, None),
                "Owner should be able to {:?}",
                action
            );
        }
    }

    #[test]
    fn owner_can_kick_anyone() {
        let owner = Permissions::ROLE_OWNER;
        assert!(can_perform(
            owner,
            Action::KickMember,
            Some(Permissions::ROLE_ADMIN)
        ));
        assert!(can_perform(
            owner,
            Action::KickMember,
            Some(Permissions::ROLE_MODERATOR)
        ));
        assert!(can_perform(
            owner,
            Action::KickMember,
            Some(Permissions::ROLE_MEMBER)
        ));
        assert!(can_perform(
            owner,
            Action::KickMember,
            Some(Permissions::ROLE_LISTENER)
        ));
    }

    #[test]
    fn admin_cannot_kick_admin() {
        let admin = Permissions::ROLE_ADMIN;
        assert!(!can_perform(
            admin,
            Action::KickMember,
            Some(Permissions::ROLE_ADMIN)
        ));
    }

    #[test]
    fn admin_can_kick_moderator_and_below() {
        let admin = Permissions::ROLE_ADMIN;
        assert!(can_perform(
            admin,
            Action::KickMember,
            Some(Permissions::ROLE_MODERATOR)
        ));
        assert!(can_perform(
            admin,
            Action::KickMember,
            Some(Permissions::ROLE_MEMBER)
        ));
        assert!(can_perform(
            admin,
            Action::KickMember,
            Some(Permissions::ROLE_LISTENER)
        ));
    }

    #[test]
    fn moderator_can_kick_member_and_listener() {
        let moderator = Permissions::ROLE_MODERATOR;
        assert!(can_perform(
            moderator,
            Action::KickMember,
            Some(Permissions::ROLE_MEMBER)
        ));
        assert!(can_perform(
            moderator,
            Action::KickMember,
            Some(Permissions::ROLE_LISTENER)
        ));
    }

    #[test]
    fn moderator_cannot_kick_moderator() {
        let moderator = Permissions::ROLE_MODERATOR;
        assert!(!can_perform(
            moderator,
            Action::KickMember,
            Some(Permissions::ROLE_MODERATOR)
        ));
    }

    #[test]
    fn admin_cannot_promote_to_admin() {
        let admin = Permissions::ROLE_ADMIN;
        assert!(!can_perform(admin, Action::PromoteToAdmin, None));
    }

    #[test]
    fn admin_can_promote_to_moderator() {
        let admin = Permissions::ROLE_ADMIN;
        assert!(can_perform(admin, Action::PromoteToModerator, None));
    }

    #[test]
    fn member_cannot_kick() {
        let member = Permissions::ROLE_MEMBER;
        assert!(!can_perform(
            member,
            Action::KickMember,
            Some(Permissions::ROLE_LISTENER)
        ));
    }

    #[test]
    fn listener_can_do_nothing() {
        let listener = Permissions::ROLE_LISTENER;
        for action in [
            Action::Speak,
            Action::CreateInvite,
            Action::IssueCredential,
            Action::ManageChannels,
            Action::RekeyGroup,
            Action::TransferOwnership,
        ] {
            assert!(
                !can_perform(listener, action, None),
                "Listener shouldn't {:?}",
                action
            );
        }
    }

    #[test]
    fn serialization_roundtrip() {
        let perms = Permissions::ROLE_ADMIN;
        let json = serde_json::to_string(&perms).unwrap();
        let restored: Permissions = serde_json::from_str(&json).unwrap();
        assert_eq!(perms, restored);
    }
}
