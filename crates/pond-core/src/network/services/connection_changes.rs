//! Who may change the pond's network links (`pond-connections.md`, "Decisions"). Reading them
//! takes any paired token; changing them can cut every phone off the pond, so it takes more.

use crate::security::domain::proven_device::DeviceRung;
use crate::user_data::domain::profile::Role;

/// The wire code every refused change answers with.
pub const NOT_ALLOWED: &str = "not_allowed";

/// Why a caller may not change the pond's network links. Each says who the caller is, never what
/// the OS allows: that is the station's capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChangeRefusal {
    #[error("Only a household member's device can change this pond's network")]
    NotAMember,
    #[error("Guests can't change this pond's network. A household member can")]
    Guest,
    #[error(
        "This request did not come from a paired device, so it cannot change the pond's network"
    )]
    NoDevice,
    #[error(
        "The pond could not read whose device this is, so it cannot let it change the network; try again"
    )]
    AttributionUnreadable,
}

impl ChangeRefusal {
    /// Short, stable label for structured logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAMember => "not_a_member",
            Self::Guest => "guest",
            Self::NoDevice => "no_device",
            Self::AttributionUnreadable => "attribution_unreadable",
        }
    }
}

/// The host credential, the device setting the pond up (`setting_up`), or a device attributed to a
/// household member who is no guest (`role` is that member's). The device setting up counts before
/// onboarding attributes it, when that cannot be read, and in a home that still holds members from
/// before a reset, so owner setup can fix the network. A guest's device may look but not change,
/// and once setup is over the claim counts for nothing: its member may be a guest since, or gone.
pub fn may_change_connections(
    host: bool,
    device: Option<&str>,
    setting_up: bool,
    attribution: &DeviceRung,
    role: Option<Role>,
) -> Result<(), ChangeRefusal> {
    if host {
        return Ok(());
    }
    if device.is_none_or(str::is_empty) {
        return Err(ChangeRefusal::NoDevice);
    }
    if setting_up {
        return Ok(());
    }
    match attribution {
        DeviceRung::Member(_) => match role {
            Some(Role::Guest) => Err(ChangeRefusal::Guest),
            Some(_) => Ok(()),
            None => Err(ChangeRefusal::AttributionUnreadable),
        },
        DeviceRung::Unattributed => Err(ChangeRefusal::NotAMember),
        DeviceRung::NoDevice => Err(ChangeRefusal::NoDevice),
        // A failed read narrows, here and of the role: it never assumes the device is a member's.
        DeviceRung::Unavailable(_) => Err(ChangeRefusal::AttributionUnreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: Option<&str> = Some("install-amina");
    const MEMBER: Option<Role> = Some(Role::Member);

    fn member() -> DeviceRung {
        DeviceRung::Member("amina".into())
    }

    #[test]
    fn the_host_may_change_whoever_else_is_asking() {
        for rung in [
            DeviceRung::NoDevice,
            DeviceRung::Unattributed,
            DeviceRung::Unavailable("database is locked".into()),
        ] {
            for device in [None, PHONE] {
                assert_eq!(
                    may_change_connections(true, device, false, &rung, None),
                    Ok(())
                );
            }
        }
    }

    #[test]
    fn the_phone_setting_up_may_change_whoever_it_is_linked_to() {
        for (rung, role) in [
            (DeviceRung::Unattributed, None),
            (DeviceRung::Unavailable("disk gone".into()), None),
            (member(), Some(Role::Guest)),
            (member(), None),
        ] {
            assert_eq!(
                may_change_connections(false, PHONE, true, &rung, role),
                Ok(()),
                "{rung:?}, {role:?}"
            );
        }
    }

    #[test]
    fn a_members_device_may_change_a_guests_may_only_look_and_an_unreadable_role_narrows() {
        let asked = |role| may_change_connections(false, PHONE, false, &member(), role);
        for role in [Role::Member, Role::Owner, Role::Developer] {
            assert_eq!(asked(Some(role)), Ok(()));
        }
        assert_eq!(asked(Some(Role::Guest)), Err(ChangeRefusal::Guest));
        assert_eq!(asked(None), Err(ChangeRefusal::AttributionUnreadable));
    }

    #[test]
    fn a_device_nobody_is_linked_to_may_only_look() {
        assert_eq!(
            may_change_connections(false, PHONE, false, &DeviceRung::Unattributed, None),
            Err(ChangeRefusal::NotAMember)
        );
    }

    #[test]
    fn no_device_or_an_unreadable_attribution_narrows() {
        for device in [None, Some("")] {
            for setting_up in [false, true] {
                assert_eq!(
                    may_change_connections(false, device, setting_up, &member(), MEMBER),
                    Err(ChangeRefusal::NoDevice),
                    "a member rung with no device on the request speaks for nobody"
                );
            }
        }
        assert_eq!(
            may_change_connections(false, PHONE, false, &DeviceRung::NoDevice, None),
            Err(ChangeRefusal::NoDevice)
        );
        let unread = DeviceRung::Unavailable("database is locked".into());
        assert_eq!(
            may_change_connections(false, PHONE, false, &unread, None),
            Err(ChangeRefusal::AttributionUnreadable)
        );
    }

    #[test]
    fn each_refusal_says_who_the_caller_is_and_has_its_own_label() {
        let refusals = [
            ChangeRefusal::NotAMember,
            ChangeRefusal::NoDevice,
            ChangeRefusal::AttributionUnreadable,
        ];
        let labels: std::collections::BTreeSet<&str> =
            refusals.iter().map(|r| r.as_str()).collect();
        assert_eq!(labels.len(), refusals.len());
        assert_eq!(
            ChangeRefusal::NotAMember.to_string(),
            "Only a household member's device can change this pond's network"
        );
        assert_eq!(NOT_ALLOWED, "not_allowed");
    }
}
