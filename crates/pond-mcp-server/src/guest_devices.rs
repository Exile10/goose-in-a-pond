//! Which devices a caller may use. A command and a reply that names devices ask the same thing,
//! so a guest is never told of a device they would be refused.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::ports::device_registry::Device;
use pond_core::user_data::ports::guest_device_access::GuestDeviceAccess;
use pond_core::user_data::ports::guest_room_access::GuestRoomAccess;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::services::household_permission::{
    may_control_device, PermissionDecision,
};

/// The devices one caller may use, read once per call.
pub(crate) enum DeviceReach {
    /// A member's, or the household's own.
    Every,
    /// An unidentified speaker's: whatever is in the rooms guests may use.
    Rooms(HashSet<String>),
    /// An invited guest's own list, until their access ends; and that of a member whose role
    /// could not be read, since a failed lookup must never widen.
    Listed {
        role: Option<Role>,
        devices: HashSet<String>,
        until: Option<DateTime<Utc>>,
    },
}

/// Why a device is not this caller's to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotForGuest {
    /// It is in no room guests may use.
    Room,
    /// It is not on the guest's own list, or their access has ended.
    Device(&'static str),
}

impl DeviceReach {
    /// Reads what `scope` and `role` may use. Anything unreadable reaches nothing.
    pub(crate) async fn of(
        scope: &ProfileScope,
        role: Option<Role>,
        rooms: &(dyn GuestRoomAccess + Send + Sync),
        devices: &(dyn GuestDeviceAccess + Send + Sync),
        profiles: &(dyn ProfileRepository + Send + Sync),
    ) -> Self {
        let profile_id = match scope {
            ProfileScope::Guest => {
                let open = rooms.accessible_room_ids().await.unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "could not read the rooms guests may use");
                    HashSet::new()
                });
                return Self::Rooms(open);
            }
            ProfileScope::Owner(id) if matches!(role, Some(Role::Guest) | None) => id,
            ProfileScope::Owner(_) | ProfileScope::Household => return Self::Every,
        };
        let read = async {
            let until = profiles.get(profile_id).await?.and_then(|p| p.guest_until);
            anyhow::Ok((devices.allowed_devices(profile_id).await?, until))
        };
        let (devices, until) = read.await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, %profile_id, "could not read the devices a guest may use");
            (HashSet::new(), None)
        });
        Self::Listed {
            role,
            devices,
            until,
        }
    }

    /// Whether this caller may use only the devices a guest was given.
    pub(crate) fn is_held(&self) -> bool {
        !matches!(self, Self::Every)
    }

    /// Whether this caller may use `device`, and if not, why.
    pub(crate) fn may_use(&self, device: &Device) -> Result<(), NotForGuest> {
        match self {
            Self::Every => Ok(()),
            Self::Rooms(open) => match &device.room_id {
                Some(room) if open.contains(room) => Ok(()),
                _ => Err(NotForGuest::Room),
            },
            Self::Listed {
                role,
                devices,
                until,
            } => match may_control_device(*role, &device.id, devices, *until, Utc::now()) {
                PermissionDecision::Allowed => Ok(()),
                PermissionDecision::Denied { reason, .. } => Err(NotForGuest::Device(reason)),
            },
        }
    }
}
