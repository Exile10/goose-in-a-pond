//! Who may remove a device, change the model, enroll remote access, reset the Pond, or control
//! a device — pure decisions over a resolved [`Role`], so a caller can render the refusal
//! (a spoken or HTTP one) without its own copy of the policy.

use crate::user_data::domain::profile::Role;
use chrono::{DateTime, Utc};
use std::collections::HashSet;

/// `Denied` carries enough to answer "why" and "who can fix it" without failing silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allowed,
    Denied {
        reason: &'static str,
        grantable_by: Role,
    },
}

impl PermissionDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, PermissionDecision::Allowed)
    }
}

pub const REASON_OWNER_ONLY_REMOVE: &str = "only the owner may remove a paired device";
pub const REASON_OWNER_ONLY_MODEL: &str = "only the owner may change the model";
pub const REASON_OWNER_ONLY_REMOTE_ACCESS: &str =
    "only the owner may enroll this Pond in remote access";
pub const REASON_OWNER_ONLY_RESET: &str = "only the owner may reset this Pond";
pub const REASON_OWNER_ONLY_ROLES: &str =
    "only the owner may change a household member's role or device access";
pub const REASON_OWNER_ONLY_LOGS: &str = "only the owner may read this Pond's logs";
pub const REASON_OWNER_ONLY_SHARED_MEMORY: &str =
    "only the owner may delete a memory the whole household shares";
pub const REASON_NOT_FOR_GUESTS: &str = "a guest may not change how this household is set up";
pub const REASON_MEMBERS_ONLY: &str = "only a member of this household may see this";
pub const REASON_NOT_THEIR_OWN: &str = "only this member or the owner may see or change their data";
pub const REASON_NOT_THEIR_SCHEDULE: &str =
    "only the member who made this schedule or the owner may change it";
pub const REASON_GUEST_DEVICE_NOT_ALLOWED: &str =
    "this guest has not been given access to this device";
pub const REASON_GUEST_ACCESS_EXPIRED: &str = "this guest's access to this device has expired";

fn owner_only(role: Option<Role>, reason: &'static str) -> PermissionDecision {
    if role == Some(Role::Owner) {
        PermissionDecision::Allowed
    } else {
        PermissionDecision::Denied {
            reason,
            grantable_by: Role::Owner,
        }
    }
}

pub fn may_remove_device(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_REMOVE)
}

pub fn may_change_model(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_MODEL)
}

pub fn may_enroll_remote_access(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_REMOTE_ACCESS)
}

pub fn may_reset_pond(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_RESET)
}

/// Granting a role or a guest's device access is itself a grant of trust — only the owner may
/// make it, same as the other owner-only actions above.
pub fn may_manage_household_roles(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_ROLES)
}

/// A member's preferences, face and voice are their own to manage, and the owner's.
pub fn may_manage_member(is_self: bool, role: Option<Role>) -> PermissionDecision {
    if is_self {
        PermissionDecision::Allowed
    } else {
        owner_only(role, REASON_NOT_THEIR_OWN)
    }
}

/// The logs hold every member's day, whoever they are about.
pub fn may_read_logs(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_LOGS)
}

/// A memory with no member is everyone's, so losing it is the owner's call. Members still delete
/// their own.
pub fn may_delete_shared_memory(role: Option<Role>) -> PermissionDecision {
    owner_only(role, REASON_OWNER_ONLY_SHARED_MEMORY)
}

/// Extensions, keys, models, rooms, skills and prompts: any member's to change, never a guest's or
/// a caller's linked to nobody in a home of several.
pub fn may_change_household(role: Option<Role>) -> PermissionDecision {
    match role {
        Some(Role::Owner | Role::Member | Role::Developer) => PermissionDecision::Allowed,
        Some(Role::Guest) | None => PermissionDecision::Denied {
            reason: REASON_NOT_FOR_GUESTS,
            grantable_by: Role::Owner,
        },
    }
}

/// The cameras and the activity list: anybody's who lives here, which `lives_here` answers for the
/// caller. Never a guest's or a caller's linked to nobody in a home of several.
pub fn may_see_household(lives_here: bool) -> PermissionDecision {
    if lives_here {
        PermissionDecision::Allowed
    } else {
        PermissionDecision::Denied {
            reason: REASON_MEMBERS_ONLY,
            grantable_by: Role::Owner,
        }
    }
}

/// Changing, pausing or deleting a schedule or rule: its maker's or the owner's. One nobody made is
/// the household's, so any member's. Never a guest's, who may have made it before becoming one.
pub fn may_change_schedule(
    made_by: Option<&str>,
    caller: Option<&str>,
    role: Option<Role>,
) -> PermissionDecision {
    match made_by {
        _ if role == Some(Role::Guest) => may_change_household(role),
        Some(_) if made_by == caller => PermissionDecision::Allowed,
        Some(_) => owner_only(role, REASON_NOT_THEIR_SCHEDULE),
        None => may_change_household(role),
    }
}

/// Owner, Member and Developer are fully trusted for device control. A Guest is restricted to
/// its own allow-list, and further to before `guest_until` when the guest's access is time-
/// limited. `role: None` (no resolved profile — an anonymous, unidentified voice) is denied the
/// same as an un-allow-listed guest: the least-privileged outcome, never assumed trust.
pub fn may_control_device(
    role: Option<Role>,
    device_id: &str,
    guest_allowed_devices: &HashSet<String>,
    guest_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> PermissionDecision {
    match role {
        Some(Role::Owner) | Some(Role::Member) | Some(Role::Developer) => {
            PermissionDecision::Allowed
        }
        Some(Role::Guest) | None => {
            if !guest_allowed_devices.contains(device_id) {
                return PermissionDecision::Denied {
                    reason: REASON_GUEST_DEVICE_NOT_ALLOWED,
                    grantable_by: Role::Owner,
                };
            }
            if guest_until.is_some_and(|until| now >= until) {
                return PermissionDecision::Denied {
                    reason: REASON_GUEST_ACCESS_EXPIRED,
                    grantable_by: Role::Owner,
                };
            }
            PermissionDecision::Allowed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(d: PermissionDecision) {
        assert_eq!(d, PermissionDecision::Allowed);
    }

    fn denied_with(d: PermissionDecision, reason: &'static str) {
        assert_eq!(
            d,
            PermissionDecision::Denied {
                reason,
                grantable_by: Role::Owner,
            }
        );
    }

    #[test]
    fn only_those_who_live_here_see_the_household() {
        allowed(may_see_household(true));
        denied_with(may_see_household(false), REASON_MEMBERS_ONLY);
    }

    #[test]
    fn a_guest_changes_no_schedule_not_even_their_own() {
        for made_by in [Some("ada"), Some("jerry"), None] {
            assert!(!may_change_schedule(made_by, Some("ada"), Some(Role::Guest)).is_allowed());
        }
    }

    #[test]
    fn a_schedule_is_its_makers_and_the_owners_to_change() {
        let may = |made_by, caller, role| may_change_schedule(made_by, caller, role).is_allowed();
        assert!(may(Some("liz"), Some("liz"), Some(Role::Member)));
        assert!(may(Some("liz"), Some("jerry"), Some(Role::Owner)));
        assert!(!may(Some("jerry"), Some("liz"), Some(Role::Member)));
        assert!(!may(Some("jerry"), None, None));
        // Nobody's is the household's.
        assert!(may(None, Some("liz"), Some(Role::Member)));
        assert!(!may(None, Some("ada"), Some(Role::Guest)));
        assert!(!may(None, None, None));
    }

    #[test]
    fn only_the_owner_may_remove_a_device() {
        allowed(may_remove_device(Some(Role::Owner)));
        for role in [
            Some(Role::Member),
            Some(Role::Guest),
            Some(Role::Developer),
            None,
        ] {
            denied_with(may_remove_device(role), REASON_OWNER_ONLY_REMOVE);
        }
    }

    #[test]
    fn the_logs_and_shared_memories_are_the_owners_and_the_setup_is_not_a_guests() {
        allowed(may_read_logs(Some(Role::Owner)));
        allowed(may_delete_shared_memory(Some(Role::Owner)));
        for role in [
            Some(Role::Member),
            Some(Role::Guest),
            Some(Role::Developer),
            None,
        ] {
            denied_with(may_read_logs(role), REASON_OWNER_ONLY_LOGS);
            denied_with(
                may_delete_shared_memory(role),
                REASON_OWNER_ONLY_SHARED_MEMORY,
            );
        }
        for role in [Role::Owner, Role::Member, Role::Developer] {
            allowed(may_change_household(Some(role)));
        }
        for role in [Some(Role::Guest), None] {
            denied_with(may_change_household(role), REASON_NOT_FOR_GUESTS);
        }
    }

    #[test]
    fn a_member_manages_themselves_and_the_owner_manages_anyone() {
        for role in [Some(Role::Member), Some(Role::Guest), None] {
            allowed(may_manage_member(true, role));
            denied_with(may_manage_member(false, role), REASON_NOT_THEIR_OWN);
        }
        allowed(may_manage_member(false, Some(Role::Owner)));
    }

    #[test]
    fn only_the_owner_may_change_the_model() {
        allowed(may_change_model(Some(Role::Owner)));
        denied_with(
            may_change_model(Some(Role::Member)),
            REASON_OWNER_ONLY_MODEL,
        );
    }

    #[test]
    fn only_the_owner_may_enroll_remote_access() {
        allowed(may_enroll_remote_access(Some(Role::Owner)));
        denied_with(
            may_enroll_remote_access(Some(Role::Guest)),
            REASON_OWNER_ONLY_REMOTE_ACCESS,
        );
    }

    #[test]
    fn only_the_owner_may_reset_the_pond() {
        allowed(may_reset_pond(Some(Role::Owner)));
        denied_with(may_reset_pond(None), REASON_OWNER_ONLY_RESET);
    }

    #[test]
    fn only_the_owner_may_manage_household_roles() {
        allowed(may_manage_household_roles(Some(Role::Owner)));
        for role in [
            Some(Role::Member),
            Some(Role::Guest),
            Some(Role::Developer),
            None,
        ] {
            denied_with(may_manage_household_roles(role), REASON_OWNER_ONLY_ROLES);
        }
    }

    #[test]
    fn owner_member_and_developer_always_control_any_device() {
        let now = Utc::now();
        for role in [Role::Owner, Role::Member, Role::Developer] {
            allowed(may_control_device(
                Some(role),
                "lamp-1",
                &HashSet::new(),
                None,
                now,
            ));
        }
    }

    #[test]
    fn a_guest_may_control_only_an_allow_listed_device() {
        let now = Utc::now();
        let allowed_devices = HashSet::from(["lamp-1".to_string()]);
        allowed(may_control_device(
            Some(Role::Guest),
            "lamp-1",
            &allowed_devices,
            None,
            now,
        ));
        denied_with(
            may_control_device(Some(Role::Guest), "lamp-2", &allowed_devices, None, now),
            REASON_GUEST_DEVICE_NOT_ALLOWED,
        );
    }

    #[test]
    fn an_anonymous_unidentified_voice_is_denied_like_an_un_allow_listed_guest() {
        let now = Utc::now();
        denied_with(
            may_control_device(None, "lamp-1", &HashSet::new(), None, now),
            REASON_GUEST_DEVICE_NOT_ALLOWED,
        );
    }

    #[test]
    fn a_guests_access_lapses_at_its_end_date() {
        let now = Utc::now();
        let allowed_devices = HashSet::from(["lamp-1".to_string()]);
        let still_future = now + chrono::Duration::hours(1);
        let already_past = now - chrono::Duration::hours(1);

        allowed(may_control_device(
            Some(Role::Guest),
            "lamp-1",
            &allowed_devices,
            Some(still_future),
            now,
        ));
        denied_with(
            may_control_device(
                Some(Role::Guest),
                "lamp-1",
                &allowed_devices,
                Some(already_past),
                now,
            ),
            REASON_GUEST_ACCESS_EXPIRED,
        );
    }

    #[test]
    fn a_guest_with_no_end_date_never_expires() {
        let now = Utc::now();
        let allowed_devices = HashSet::from(["lamp-1".to_string()]);
        allowed(may_control_device(
            Some(Role::Guest),
            "lamp-1",
            &allowed_devices,
            None,
            now,
        ));
    }
}
