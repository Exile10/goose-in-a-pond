//! Who may change what belongs to one member: that member, or the household's owner. A
//! conversation is narrower: its own member, or the device it was started on.

use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{request::Parts, StatusCode},
    Extension, Json,
};
use pond_core::security::domain::proven_device::DeviceRung;
use pond_core::security::ports::policy::Principal;
use pond_core::security::ports::remote_access::TailnetMachine;
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::services::household_permission::{may_manage_member, PermissionDecision};
use serde_json::{json, Value};

use crate::routes::{
    acting_member, caller_may_read_session, device_attribution, on_this_host, permission_denied,
    proven_device, resolve_role, resolve_role_from_principal,
};
use crate::AppState;

type Refusal = (StatusCode, Json<Value>);

/// Who sent a request: the device its token proves, and whether it came from this machine.
pub(crate) struct Caller {
    principal: Option<Extension<Principal>>,
    on_host: bool,
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let sent = &parts.extensions;
        Ok(Self {
            principal: sent.get::<Principal>().cloned().map(Extension),
            on_host: on_this_host(
                sent.get::<ConnectInfo<std::net::SocketAddr>>().copied(),
                sent.get::<crate::insecure_dev::InsecureDevTransport>()
                    .is_some(),
                sent.get::<TailnetMachine>().is_some(),
            ),
        })
    }
}

impl Caller {
    pub(crate) fn principal(&self) -> Option<&Extension<Principal>> {
        self.principal.as_ref()
    }

    pub(crate) fn device(&self) -> Option<&str> {
        self.principal.as_ref()?.device_id.as_deref()
    }
}

/// The caller's role: their device's member's, else the main member's for the pond's own screen. A
/// caller linked to nobody has none, unless the household is one person.
pub(crate) async fn caller_role(state: &Arc<AppState>, caller: &Caller) -> Option<Role> {
    match acting_member(state, caller.principal.as_ref(), caller.on_host).await {
        Some(member) => resolve_role(state, &ProfileScope::Owner(member)).await,
        None => match resolve_role_from_principal(state, caller.principal.as_ref()).await {
            None if own_screen_without_a_primary(state, caller).await => Some(Role::Owner),
            role => role,
        },
    }
}

/// The member a caller makes things as: their device's, else the main member for the pond's own
/// screen, else the only member there is.
pub(crate) async fn member_of(state: &Arc<AppState>, caller: &Caller) -> Option<String> {
    match acting_member(state, caller.principal.as_ref(), caller.on_host).await {
        Some(member) => Some(member),
        None => crate::member_notes::sole_member(state).await,
    }
}

/// The pond's own screen while no primary member is set, as after that member is deleted. It keeps
/// the owner's permissions, or nobody there could set the household up again; it still acts as no
/// member, so [`manages`] gives it nobody's data. A failed read is not such a screen.
async fn own_screen_without_a_primary(state: &Arc<AppState>, caller: &Caller) -> bool {
    if !caller.on_host {
        return false;
    }
    let device = proven_device(caller.principal.as_ref());
    if let Some(device_id) = device.id() {
        let read = device_attribution(state).device_profile(device_id).await;
        match device.rung(read) {
            DeviceRung::NoDevice | DeviceRung::Unattributed => {}
            DeviceRung::Member(_) | DeviceRung::Unavailable(_) => return false,
        }
    }
    match state.settings_repo.get().await {
        Ok(settings) => settings
            .primary_profile_id
            .is_none_or(|id| id.trim().is_empty()),
        Err(e) => {
            tracing::warn!(error = %e, "could not read the primary member; not the owner's screen");
            false
        }
    }
}

/// Whether the caller may see and change `profile_id`'s own data.
pub(crate) async fn manages(
    state: &Arc<AppState>,
    caller: &Caller,
    profile_id: &str,
) -> PermissionDecision {
    match acting_member(state, caller.principal.as_ref(), caller.on_host).await {
        Some(member) => {
            let is_self = member == profile_id;
            may_manage_member(
                is_self,
                resolve_role(state, &ProfileScope::Owner(member)).await,
            )
        }
        // In a household of one, a caller linked to nobody can only be that member.
        None => {
            let sole = crate::member_notes::sole_member(state).await;
            may_manage_member(sole.as_deref() == Some(profile_id), None)
        }
    }
}

/// Refuses with a 403 naming the owner, unless the caller [`manages`] this member.
pub(crate) async fn require_manages(
    state: &Arc<AppState>,
    caller: &Caller,
    profile_id: &str,
) -> Result<(), Refusal> {
    let PermissionDecision::Denied {
        reason,
        grantable_by,
    } = manages(state, caller, profile_id).await
    else {
        return Ok(());
    };
    tracing::warn!(
        kind = "member_data_refused",
        profile_id,
        device = caller.device().unwrap_or("none"),
        "a caller tried to change another member's data"
    );
    Err(permission_denied(state, reason, grantable_by).await)
}

/// Refuses unless the conversation is the caller's member's, nobody's, or was started on this very
/// device: a shared screen keeps the conversation a face identified. The refusal reads as a missing
/// conversation, so an id can't be probed.
pub(crate) async fn require_session(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<(), Refusal> {
    if caller_may_read_session(state, caller.principal.as_ref(), session_id).await {
        return Ok(());
    }
    let started_here = (caller.device().is_some() || caller.on_host)
        && state
            .session_storage
            .get_session(session_id)
            .await
            .is_ok_and(|session| session.surface_device_id.as_deref() == caller.device());
    if started_here {
        return Ok(());
    }
    Err(missing_session(caller, session_id))
}

/// [`require_session`] without the shared screen: changing whose a conversation is would open it to
/// whoever stands there next.
pub(crate) async fn require_session_owner(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<(), Refusal> {
    if caller_may_read_session(state, caller.principal.as_ref(), session_id).await {
        return Ok(());
    }
    Err(missing_session(caller, session_id))
}

fn missing_session(caller: &Caller, session_id: &str) -> Refusal {
    tracing::warn!(
        kind = "session_change_refused",
        session_id,
        device = caller.device().unwrap_or("none"),
        "a caller asked for a conversation that is missing or another member's"
    );
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": format!("Session not found: {session_id}")})),
    )
}
