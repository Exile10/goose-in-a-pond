//! Who may change a device row, and how a partial edit lands on it.

use crate::user_data::domain::profile::Role;
use crate::user_data::ports::device_registry::{Device, UpdateDeviceRequest};
use crate::user_data::services::household_permission::{may_change_household, PermissionDecision};

/// The client types a pairing records as a row's `device_type`: such a row is that client's own.
pub const PAIRED_CLIENT_TYPES: [&str; 3] = ["gotg", "desktop", "cli"];

pub fn is_paired_client(device_type: &str) -> bool {
    PAIRED_CLIENT_TYPES.contains(&device_type)
}

/// Why a device row is not the caller's to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditRefused {
    /// It is another paired client's own row.
    AnothersClient,
    /// It is a shared row, and the caller may not change how the household is set up.
    NotTheHousehold {
        reason: &'static str,
        grantable_by: Role,
    },
}

/// A paired client's row is changed only by that client or the host, so one phone cannot rename
/// another member's. A shared row (a light, a lock) is the household's: its room decides which
/// guests may use it, so a guest does not change it.
pub fn may_edit(
    row: &Device,
    caller_device: Option<&str>,
    caller_is_host: bool,
    caller_role: Option<Role>,
) -> Result<(), EditRefused> {
    if caller_is_host || caller_device == Some(row.id.as_str()) {
        return Ok(());
    }
    if is_paired_client(&row.device_type) {
        return Err(EditRefused::AnothersClient);
    }
    match may_change_household(caller_role) {
        PermissionDecision::Allowed => Ok(()),
        PermissionDecision::Denied {
            reason,
            grantable_by,
        } => Err(EditRefused::NotTheHousehold {
            reason,
            grantable_by,
        }),
    }
}

/// A partial edit. `None` keeps the stored value; for hostname and room, `Some(None)` or a blank
/// string clears it, because the Configure panel sends an empty field to mean "none".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceEdit {
    pub name: Option<String>,
    pub hostname: Option<Option<String>>,
    pub room_id: Option<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeviceEditError {
    #[error("a device's name cannot be empty")]
    EmptyName,
}

pub fn merge(current: &Device, edit: DeviceEdit) -> Result<UpdateDeviceRequest, DeviceEditError> {
    let name = match edit.name {
        Some(name) if name.trim().is_empty() => return Err(DeviceEditError::EmptyName),
        Some(name) => name.trim().to_string(),
        None => current.name.clone(),
    };
    let field = |edited: Option<Option<String>>, stored: &Option<String>| match edited {
        None => stored.clone(),
        Some(value) => value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
    };
    Ok(UpdateDeviceRequest {
        name,
        hostname: field(edit.hostname, &current.hostname),
        room_id: field(edit.room_id, &current.room_id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, device_type: &str) -> Device {
        Device {
            id: id.into(),
            name: "Old".into(),
            device_type: device_type.into(),
            hostname: Some("old-host".into()),
            ip_address: None,
            capabilities: vec![],
            registered_at: "2026-10-17T00:00:00Z".into(),
            last_seen: None,
            is_online: true,
            room_id: Some("room-kitchen".into()),
        }
    }

    #[test]
    fn a_phone_edits_its_own_row_and_not_another_phones() {
        let amina = row("install-amina", "gotg");
        for role in [Some(Role::Member), Some(Role::Guest), None] {
            assert_eq!(may_edit(&amina, Some("install-amina"), false, role), Ok(()));
        }
        for (caller, role) in [
            (Some("install-liz"), Some(Role::Owner)),
            (None, Some(Role::Owner)),
            (Some("install-ada"), Some(Role::Guest)),
        ] {
            assert_eq!(
                may_edit(&amina, caller, false, role),
                Err(EditRefused::AnothersClient)
            );
        }
    }

    #[test]
    fn the_host_edits_any_row() {
        for device_type in ["gotg", "desktop", "matter_light"] {
            let row = row("device-1", device_type);
            assert_eq!(may_edit(&row, Some("install-liz"), true, None), Ok(()));
        }
    }

    #[test]
    fn a_shared_row_is_any_members_to_edit_and_no_guests() {
        for device_type in ["matter_light", "sensor", "pond", "smart_speaker"] {
            let shared = row("matter-7", device_type);
            let edited_by = |role| may_edit(&shared, Some("install-1"), false, role);
            for role in [Role::Owner, Role::Member, Role::Developer] {
                assert_eq!(edited_by(Some(role)), Ok(()));
            }
            for role in [Some(Role::Guest), None] {
                assert!(matches!(
                    edited_by(role),
                    Err(EditRefused::NotTheHousehold { .. })
                ));
            }
        }
    }

    #[test]
    fn every_pairing_client_type_is_a_paired_client() {
        for device_type in PAIRED_CLIENT_TYPES {
            assert!(is_paired_client(device_type));
        }
        assert!(!is_paired_client("matter_light"));
    }

    #[test]
    fn omitted_fields_keep_their_stored_values() {
        let merged = merge(
            &row("d", "gotg"),
            DeviceEdit {
                name: Some("  Amina's iPhone ".into()),
                ..DeviceEdit::default()
            },
        )
        .unwrap();
        assert_eq!(merged.name, "Amina's iPhone");
        assert_eq!(merged.hostname.as_deref(), Some("old-host"));
        assert_eq!(merged.room_id.as_deref(), Some("room-kitchen"));
    }

    #[test]
    fn a_null_or_blank_field_clears_it_and_no_name_keeps_the_name() {
        let merged = merge(
            &row("d", "gotg"),
            DeviceEdit {
                name: None,
                hostname: Some(None),
                room_id: Some(Some("  ".into())),
            },
        )
        .unwrap();
        assert_eq!(merged.name, "Old");
        assert_eq!(merged.hostname, None);
        assert_eq!(merged.room_id, None);
    }

    #[test]
    fn a_blank_name_is_refused() {
        let edit = DeviceEdit {
            name: Some("   ".into()),
            ..DeviceEdit::default()
        };
        assert_eq!(
            merge(&row("d", "gotg"), edit).unwrap_err(),
            DeviceEditError::EmptyName
        );
    }
}
