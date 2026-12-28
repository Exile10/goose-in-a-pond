//! Who may change what belongs to one member: that member, or the household's owner. A
//! conversation is narrower: its own member, or the device it was started on.

use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{request::Parts, StatusCode},
    Extension, Json,
};
use pond_core::mcp::domain::notification_history::NoticeReach;
use pond_core::security::domain::proven_device::DeviceRung;
use pond_core::security::ports::policy::Principal;
use pond_core::security::ports::remote_access::TailnetMachine;
use pond_core::shared::domain::session_activity::SessionOrigin;
use pond_core::shared::services::goose_thread;
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::domain::session::{
    IdentificationSource, Session, SessionIdentity, SessionReader, SessionSurface,
};
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::session_storage::SessionStorageError;
use pond_core::user_data::services::household_permission::{
    may_manage_member, may_see_household, PermissionDecision,
};
use serde_json::{json, Value};

use crate::routes::{
    acting_member, device_attribution, is_the_setup_wizard, on_this_host, permission_denied,
    proven_device, resolve_role, resolve_role_from_principal, scope_and_certainty,
};
use crate::AppState;

type Refusal = (StatusCode, Json<Value>);

/// Who sent a request: the device its token proves, and whether it came from this machine.
#[derive(Clone)]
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

    pub(crate) fn on_host(&self) -> bool {
        self.on_host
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

/// Whether the caller is one of the household, a guest aside: a member's device or the pond's own
/// screen, as [`session_reader`] has it.
pub(crate) async fn is_member(state: &Arc<AppState>, caller: &Caller) -> Result<bool, Refusal> {
    Ok(session_reader(state, caller).await?.is_member)
}

/// Whether the caller may see what happens in the home, its cameras and its notices: one of the
/// household ([`is_member`]), or the setup wizard, whose phone is linked to nobody until it is done.
pub(crate) async fn lives_here(state: &Arc<AppState>, caller: &Caller) -> Result<bool, Refusal> {
    Ok(is_member(state, caller).await? || is_the_setup_wizard(state, caller.principal()).await)
}

/// Whether the caller is a visitor, who is not shown what the household wrote and set up: anyone who
/// does not live here ([`lives_here`]). A caller the pond cannot place is refused ([`cannot_tell`])
/// rather than taken for one, or a member would be shown a blank where their own words are and could
/// save it over them.
pub(crate) async fn is_a_visitor(state: &Arc<AppState>, caller: &Caller) -> Result<bool, Refusal> {
    Ok(!lives_here(state, caller).await?)
}

/// Logs that a visitor was answered without `count` of the household's own `what`. An answer that
/// held none of it says nothing.
pub(crate) fn log_withheld(caller: &Caller, what: &'static str, count: usize) {
    if count == 0 {
        return;
    }
    tracing::info!(
        target: "giap::trace",
        kind = "household_words_withheld",
        device = caller.device().unwrap_or("none"),
        what,
        count,
        "a caller who does not live here was answered without the household's own words"
    );
}

/// Which notices the caller's device may be shown: the household's too, or only its own.
pub(crate) async fn notice_reach(
    state: &Arc<AppState>,
    caller: &Caller,
) -> Result<NoticeReach, Refusal> {
    Ok(match lives_here(state, caller).await? {
        true => NoticeReach::Household,
        false => NoticeReach::OwnOnly,
    })
}

/// Refuses with a 403 naming the owner, unless the caller lives here or asks about themselves.
pub(crate) async fn require_household_or_self(
    state: &Arc<AppState>,
    caller: &Caller,
    profile_id: &str,
) -> Result<(), Refusal> {
    let known = lives_here(state, caller).await?
        || acting_member(state, caller.principal(), caller.on_host)
            .await
            .as_deref()
            == Some(profile_id);
    let PermissionDecision::Denied {
        reason,
        grantable_by,
    } = may_see_household(known)
    else {
        return Ok(());
    };
    tracing::warn!(
        target: "giap::trace",
        kind = "member_data_refused",
        profile_id,
        device = caller.device().unwrap_or("none"),
        "a caller who does not live here asked about a member"
    );
    Err(permission_denied(state, reason, grantable_by).await)
}

/// Whether a member's device, or the pond's own screen, sent a chat turn. A caller the pond cannot
/// read, which it has logged, is taken for a visitor.
pub(crate) async fn sent_by_member(state: &Arc<AppState>, caller: &Caller) -> bool {
    is_member(state, caller).await.unwrap_or(false)
}

/// [`sent_by_member`] for a turn the pond runs itself to answer what was asked before: its sender
/// has gone, so the device the conversation was begun on speaks for them.
pub(crate) async fn begun_by_member(state: &Arc<AppState>, session_id: &str) -> bool {
    let begun_on = match state.session_storage.get_session(session_id).await {
        Ok(session) => session.surface_device_id,
        Err(e) => {
            tracing::warn!(error = %e, session_id, "could not read what a conversation was begun on");
            return false;
        }
    };
    let Some(device_id) = begun_on else {
        return true;
    };
    match device_attribution(state).device_profile(&device_id).await {
        Ok(Some(member)) => !is_a_guest(state, &ProfileScope::Owner(member)).await,
        // A phone linked to nobody is a visitor's only where several live, as on a live turn.
        Ok(None) => match state.profile_repo.list().await {
            Ok(profiles) => profiles.len() <= 1,
            Err(e) => {
                tracing::warn!(error = %e, session_id, "could not count who lives here");
                false
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, session_id, "could not read whose device began a conversation");
            false
        }
    }
}

/// A role that cannot be read is taken for a guest's.
pub(crate) async fn is_a_guest(state: &Arc<AppState>, member: &ProfileScope) -> bool {
    matches!(resolve_role(state, member).await, None | Some(Role::Guest))
}

/// Whether a chat turn came from a visitor: a guest's own device, or one linked to nobody
/// (`AgentRequest::from_visitor`). `sent_by_member` tells the pond's own screen, and a member's
/// locked phone, from a phone nobody owns.
pub(crate) async fn turn_is_a_visitors(
    state: &Arc<AppState>,
    scope: &ProfileScope,
    sent_by_member: bool,
) -> bool {
    match scope {
        ProfileScope::Household => false,
        ProfileScope::Guest => !sent_by_member,
        ProfileScope::Owner(_) => is_a_guest(state, scope).await,
    }
}

/// Whether the caller's device is known to be linked to nobody. A failed read is not known.
async fn linked_to_nobody(state: &Arc<AppState>, caller: &Caller) -> bool {
    let device = proven_device(caller.principal.as_ref());
    let Some(device_id) = device.id() else {
        return true;
    };
    let read = device_attribution(state).device_profile(device_id).await;
    match device.rung(read) {
        DeviceRung::NoDevice | DeviceRung::Unattributed => true,
        DeviceRung::Member(_) | DeviceRung::Unavailable(_) => false,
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
    if !caller.on_host || !linked_to_nobody(state, caller).await {
        return false;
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

/// Who is asking for a conversation, from their device alone: resolving them from the conversation
/// asked for would make every unattributed caller its member. When the pond can't read who they are
/// it says so: a 404 would have their app let go of a conversation that is still theirs.
pub(crate) async fn session_reader(
    state: &Arc<AppState>,
    caller: &Caller,
) -> Result<SessionReader, Refusal> {
    let (scope, certain) = scope_and_certainty(state, caller.principal()).await;
    if !certain {
        return Err(cannot_tell());
    }
    let is_member = match &scope {
        ProfileScope::Household => true,
        // Linked to nobody. The pond's own screen is the household's even while its main member is
        // a guest.
        ProfileScope::Guest => caller.on_host,
        ProfileScope::Owner(member) => match state.profile_repo.get(member).await {
            Ok(Some(profile)) => {
                crate::pairing_lock::seated_role(state, member, profile.role).await != Role::Guest
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(error = %e, "could not read the role of a conversation's reader");
                return Err(cannot_tell());
            }
        },
    };
    Ok(SessionReader {
        scope,
        is_member,
        device_id: caller.device().map(str::to_owned),
    })
}

/// The conversation, or `None` when the pond has none by this id.
async fn stored_session(
    state: &Arc<AppState>,
    session_id: &str,
) -> Result<Option<Session>, Refusal> {
    match state.session_storage.get_session(session_id).await {
        Ok(session) => Ok(Some(session)),
        Err(SessionStorageError::SessionNotFound(_)) => Ok(None),
        Err(e) => {
            tracing::warn!(error = %e, session_id, "could not read whose conversation this is");
            Err(cannot_tell())
        }
    }
}

/// Whether the caller may read this conversation ([`SessionReader::reads`]). A missing one is not
/// theirs to read.
pub(crate) async fn caller_may_read_session(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<bool, Refusal> {
    match stored_session(state, session_id).await? {
        Some(session) => Ok(session_reader(state, caller).await?.reads(&session)),
        None => Ok(false),
    }
}

/// Whom a conversation says is using this device, where that is evidence: the device is a shared
/// screen linked to nobody, the conversation was begun on it, and a face named them. A device's own
/// word for who is using it counts only on the pond's own screen. A voice never does: only the room
/// writes one, in a conversation of its own. Once the member's own phone has taken a turn in it, the
/// conversation holds what was said there too, and the screen no longer goes on with it.
pub(crate) async fn identified_here(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<Option<SessionIdentity>, Refusal> {
    let Some(session) = stored_session(state, session_id).await? else {
        return Ok(None);
    };
    let began_here = match caller.device() {
        Some(device) => session.surface_device_id.as_deref() == Some(device),
        // Nothing to compare: only what this machine began the same way.
        None => {
            caller.on_host
                && session.surface == Some(SessionSurface::Pond)
                && session.surface_device_id.is_none()
        }
    };
    if !began_here || !linked_to_nobody(state, caller).await {
        return Ok(None);
    }
    let identity = state
        .session_storage
        .get_session_identity(session_id)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, session_id, "could not read who a conversation identified");
            cannot_tell()
        })?;
    let proven = match identity.source {
        IdentificationSource::Face => true,
        IdentificationSource::Explicit => caller.on_host,
        IdentificationSource::PairedDevice
        | IdentificationSource::Voice
        | IdentificationSource::Unknown => false,
    };
    Ok((proven && identity.profile_id.is_some()).then_some(identity))
}

/// Refuses unless the caller may read the conversation, or it was begun on this shared screen and
/// a face named its member there ([`identified_here`]). The refusal reads as a missing
/// conversation; one that really is missing passes, for the route to say so in its own words.
pub(crate) async fn require_session(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<(), Refusal> {
    if is_unknown_session(state, session_id).await?
        || caller_may_use_session(state, caller, session_id).await?
    {
        return Ok(());
    }
    Err(missing_session(caller, session_id))
}

/// [`require_session`] for a turn, which may also begin a conversation. An id the pond writes its
/// own under is not a caller's to begin, or a member's Goose thread would become the caller's;
/// their own thread is theirs even after they cleared it.
pub(crate) async fn require_session_for_turn(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<(), Refusal> {
    if !is_unknown_session(state, session_id).await? {
        return require_session(state, caller, session_id).await;
    }
    if SessionOrigin::of(session_id).is_human() {
        return Ok(());
    }
    let member = match session_reader(state, caller).await?.scope {
        ProfileScope::Owner(member) => Some(member),
        ProfileScope::Household => match state.profile_repo.list().await {
            Ok(mut members) if members.len() == 1 => members.pop().map(|member| member.id),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(error = %e, "could not read whose Goose thread a turn begins");
                return Err(cannot_tell());
            }
        },
        ProfileScope::Guest => None,
    };
    if member.is_some_and(|member| session_id == goose_thread::thread_id(Some(&member))) {
        return Ok(());
    }
    Err(missing_session(caller, session_id))
}

/// Whether the caller may go on with a conversation the pond has: one they may read, or one a face
/// named its member in on this shared screen. A missing one is nobody's to go on with.
pub(crate) async fn caller_may_use_session(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<bool, Refusal> {
    Ok(caller_may_read_session(state, caller, session_id).await?
        || identified_here(state, caller, session_id).await?.is_some())
}

/// Whether the pond has no such conversation.
pub(crate) async fn is_unknown_session(
    state: &Arc<AppState>,
    session_id: &str,
) -> Result<bool, Refusal> {
    Ok(stored_session(state, session_id).await?.is_none())
}

/// [`require_session`] without the shared screen: changing whose a conversation is would open it to
/// whoever stands there next.
pub(crate) async fn require_session_owner(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<(), Refusal> {
    if is_unknown_session(state, session_id).await?
        || caller_may_read_session(state, caller, session_id).await?
    {
        return Ok(());
    }
    Err(missing_session(caller, session_id))
}

/// Whose vote on a conversation's answers this caller casts and reads: the conversation's own
/// member, which a shared screen that recognised them acts for too, else the caller. `None` when
/// that is nobody. Asked after [`require_session`] or [`caller_may_read_session`], never instead.
pub(crate) async fn voter(
    state: &Arc<AppState>,
    caller: &Caller,
    session_id: &str,
) -> Result<Option<String>, Refusal> {
    match stored_session(state, session_id).await? {
        Some(session) if session.profile_id.is_some() => {
            // Asked again of this row: a member may have taken the conversation since the check.
            if session_reader(state, caller).await?.reads(&session)
                || identified_here(state, caller, session_id).await?.is_some()
            {
                Ok(session.profile_id)
            } else {
                Err(missing_session(caller, session_id))
            }
        }
        Some(_) => Ok(member_of(state, caller).await),
        None => Err(missing_session(caller, session_id)),
    }
}

/// The pond could not read whose conversation it is, or who is asking. Not a refusal: asked again it
/// may well answer.
pub(crate) fn cannot_tell() -> Refusal {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "the pond could not check whose conversation this is; try again"})),
    )
}

fn missing_session(caller: &Caller, session_id: &str) -> Refusal {
    tracing::warn!(
        kind = "session_change_refused",
        session_id,
        device = caller.device().unwrap_or("none"),
        "a caller asked for a conversation that is missing or not theirs"
    );
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": format!("Session not found: {session_id}")})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grace was let into a conversation that was nobody's, and Ada's phone took it before her vote
    /// was looked up. She must not act as Ada.
    #[tokio::test]
    async fn a_conversation_taken_since_the_check_gives_no_one_else_its_members_vote() {
        let pond = crate::test_support::app_state().await;
        let state = Arc::new(pond.state);
        for who in ["ada", "grace"] {
            for insert in [
                "INSERT INTO profiles (id, display_name, avatar_emoji, role) \
                 VALUES (?1, ?1, '', 'member')",
                "INSERT INTO devices (id, name, device_type, profile_id) \
                 VALUES (?1, ?1, 'gotg', ?1)",
            ] {
                sqlx::query(insert)
                    .bind(who)
                    .execute(&state.db.system)
                    .await
                    .unwrap();
            }
        }
        let phone_of = |who: &str| Caller {
            principal: Some(Extension(Principal::token(who).with_device(who))),
            on_host: false,
        };
        let (ada, grace) = (phone_of("ada"), phone_of("grace"));
        let storage = &state.session_storage;
        storage.create_session("open".into()).await.unwrap();
        assert!(caller_may_read_session(&state, &grace, "open")
            .await
            .unwrap());
        assert_eq!(
            voter(&state, &grace, "open").await.unwrap().as_deref(),
            Some("grace")
        );

        let adas = SessionIdentity {
            profile_id: Some("ada".into()),
            source: IdentificationSource::PairedDevice,
            confidence: None,
        };
        storage.set_session_identity("open", &adas).await.unwrap();

        let (status, _) = voter(&state, &grace, "open").await.unwrap_err();
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            voter(&state, &ada, "open").await.unwrap().as_deref(),
            Some("ada")
        );
    }
}
