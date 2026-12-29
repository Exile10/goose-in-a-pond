//! The calling session from the `_meta` Goose stamps on each call: the only trustworthy
//! per-call channel (a `session_id` param is model-filled; `current_session_id()` races).

use pond_core::security::ports::draft_authority::DraftAuthority;
use pond_core::shared::domain::orchestration::DelegationAuthority;
use pond_core::shared::services::child_sessions::{process_child_sessions, ChildSessionRegistry};
use pond_core::shared::services::turn_authority::TurnAuthorityRegistry;
use pond_core::user_data::domain::device_place::DevicePlace;
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::services::identity_resolution::scope_without_evidence;
use rmcp::model::RequestMetaObject;
use rmcp::service::RequestContext;
use rmcp::RoleServer;
use std::sync::Arc;

/// Goose's `SESSION_ID_HEADER`, duplicated: this crate must not depend on the goose submodule.
pub const SESSION_ID_META_KEY: &str = "agent-session-id";

/// The engine session id behind this call. Key matched case-insensitively, as Goose does;
/// blank is `None`, or every unbound caller would share one session.
pub fn session_from_meta(meta: &RequestMetaObject) -> Option<String> {
    meta.0
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(SESSION_ID_META_KEY))
        .and_then(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The scope of the live turn behind this call's `_meta`, else of the helper it delegated to.
/// `turns` is `None` to read the registry installed with the orchestrator.
pub fn turn_scope(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
    children: &ChildSessionRegistry,
) -> Option<ProfileScope> {
    let session = session_from_meta(meta)?;
    turns
        .or_else(|| crate::installed_orchestrator_deps().map(|deps| deps.authorities()))
        .and_then(|turns| turns.authority_for_engine_session(&session))
        .map(|authority| authority.profile_scope().clone())
        .or_else(|| children.scope_of(&session))
}

/// The pond session of the live turn behind this call, e.g. `sched-...` for a scheduled run.
pub fn turn_session(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> Option<String> {
    live_authority(meta, turns).map(|authority| authority.session_id().to_string())
}

/// What the live turn behind this call may do; `turns` as in [`turn_scope`].
fn live_authority(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> Option<DelegationAuthority> {
    let session = session_from_meta(meta)?;
    turns
        .or_else(|| crate::installed_orchestrator_deps().map(|deps| deps.authorities()))
        .and_then(|turns| turns.authority_for_engine_session(&session))
}

/// The pond session prefix of a schedule's run (`schedule_executors.rs`). A chat caller can choose
/// it too, so it may only refuse something, as the unlock check does.
pub(crate) const SCHEDULE_SESSION_PREFIX: &str = "sched-";

/// The one member the live turn behind this call is for, a guest with a profile included; `None`
/// when it is the household's or nobody's.
pub(crate) fn turn_member(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> Option<String> {
    match live_authority(meta, turns)?.profile_scope() {
        ProfileScope::Owner(id) => Some(id.clone()),
        ProfileScope::Household | ProfileScope::Guest => None,
    }
}

/// Whether the live turn behind this call is held as nobody's, as a run a guest left behind is: its
/// conversation has nobody recorded in it, so alone it reads as the household's.
pub(crate) fn turn_is_nobodys(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    live_authority(meta, turns).is_some_and(|turn| turn.profile_scope().excludes_everything())
}

/// Whether the live turn behind this call was sent from a guest's device or one linked to nobody,
/// or is a run a guest left behind, or this is a helper such a turn asked for. A voice in the room
/// and the household's own schedules are never one, though they too may be nobody's.
pub(crate) fn turn_is_a_visitors(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    match live_authority(meta, turns) {
        Some(turn) => turn.from_visitor(),
        None => session_from_meta(meta)
            .is_some_and(|helper| process_child_sessions().is_a_visitors(&helper)),
    }
}

/// Whether someone Goose cannot recognise is asking in the live turn behind this call: a voice in a
/// home of several, whoever is at the pond's own screen, or whoever holds a locked phone. A
/// visitor's turn ([`turn_is_a_visitors`]) and a run, which nobody asked for, never are.
pub(crate) fn turn_is_an_unknown_voices(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    live_authority(meta, turns).is_some_and(|turn| {
        turn.profile_scope().excludes_everything() && !turn.is_unattended() && !turn.from_visitor()
    })
}

/// Whether an unrecognised voice went on in a member's conversation to ask for the live turn behind
/// this call, or this is a helper such a turn asked for.
pub(crate) fn turn_is_an_unknown_follow_up(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    match live_authority(meta, turns) {
        Some(turn) => turn.unknown_follow_up(),
        None => session_from_meta(meta)
            .is_some_and(|helper| process_child_sessions().is_an_unknown_follow_ups(&helper)),
    }
}

/// Whether the live turn behind this call is the whole household's, as in a home of one or one
/// with no members yet. A call with no live turn is not.
pub(crate) fn turn_is_the_households(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    live_authority(meta, turns)
        .is_some_and(|turn| matches!(turn.profile_scope(), ProfileScope::Household))
}

/// Whether the live turn behind this call was sent from a locked phone, a member's own included.
pub(crate) fn turn_is_from_a_locked_phone(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    live_authority(meta, turns).is_some_and(|turn| turn.device_locked())
}

/// Where the phone that sent the live turn behind this call is, when its person shares it. `None`
/// for a helper, an ended turn, and any call with no phone behind it.
pub(crate) fn turn_place(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> Option<DevicePlace> {
    live_authority(meta, turns)?.device_place().cloned()
}

/// Whether a schedule or an automation started the live turn behind this call, so nobody asked it.
pub(crate) fn turn_is_unattended(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> bool {
    live_authority(meta, turns).is_some_and(|turn| turn.is_unattended())
}

/// The household run this call belongs to, by its pond session, when the scheduler started the turn:
/// told by the turn's own mark, never by a session name, which a chat caller chooses. One made for
/// a known member is that member's own turn.
pub(crate) fn scheduled_run(
    meta: &RequestMetaObject,
    turns: Option<Arc<TurnAuthorityRegistry>>,
) -> Option<String> {
    live_authority(meta, turns)
        .filter(|turn| {
            turn.is_unattended() && !matches!(turn.profile_scope(), ProfileScope::Owner(_))
        })
        .map(|turn| turn.session_id().to_string())
}

/// Whose call this is: the scope a direct dispatch carried, else the turn's, else an unidentified
/// speaker's, which is the whole household's only where it has one member.
pub async fn caller_scope(
    ctx: &RequestContext<RoleServer>,
    turns: Option<Arc<TurnAuthorityRegistry>>,
    children: &ChildSessionRegistry,
    profiles: &(dyn ProfileRepository + Send + Sync),
) -> ProfileScope {
    if let Some(scope) = ctx.extensions.get::<ProfileScope>() {
        return scope.clone();
    }
    if let Some(scope) = turn_scope(&ctx.meta, turns, children) {
        return scope;
    }
    let scope = scope_without_evidence(Some(profiles)).await;
    tracing::debug!(
        ?scope,
        "no turn resolves this call's caller; reading it as an unidentified speaker"
    );
    scope
}

/// The caller's household role: carried by a direct dispatch, else their profile's. `Household`
/// (one member, or a household-wide turn) is trusted as the owner; `Guest` has no profile and so
/// no role, and nor has a member whose profile cannot be read.
pub async fn caller_role(
    ctx: &RequestContext<RoleServer>,
    scope: &ProfileScope,
    profiles: &(dyn ProfileRepository + Send + Sync),
) -> Option<Role> {
    if let Some(role) = ctx.extensions.get::<Role>() {
        return Some(*role);
    }
    role_of(scope, profiles).await
}

/// The household role `scope` holds now, as [`caller_role`] reads it for a turn.
pub(crate) async fn role_of(
    scope: &ProfileScope,
    profiles: &(dyn ProfileRepository + Send + Sync),
) -> Option<Role> {
    match scope {
        ProfileScope::Owner(id) => match profiles.get(id).await {
            Ok(found) => found.map(|member| member.role),
            Err(e) => {
                tracing::warn!(error = %e, "could not read the caller's role; holding them as a guest");
                None
            }
        },
        ProfileScope::Household => Some(Role::Owner),
        ProfileScope::Guest => None,
    }
}

/// The household member speaking in this call, or why there is none. An unidentified
/// speaker in a one-member household can only be that member. A live turn held as nobody's has none,
/// whoever its conversation names: a device can claim a conversation while its turn runs, and the run
/// of a schedule a guest left behind is known by its turn alone.
pub async fn speaking_member(
    authority: Option<Arc<dyn DraftAuthority>>,
    turns: Option<Arc<TurnAuthorityRegistry>>,
    meta: &RequestMetaObject,
) -> Result<String, &'static str> {
    const NOT_ONE_MEMBER: &str = "the speaker is not identified as one household member";
    let authority = authority.ok_or("this pond cannot tell who is speaking")?;
    let session = session_from_meta(meta).ok_or("this call carries no session")?;
    if turn_is_nobodys(meta, turns) {
        tracing::debug!(
            "this turn is held as nobody's; not reading a member from its conversation"
        );
        return Err(NOT_ONE_MEMBER);
    }
    match authority.actor_for_engine_session(&session).await {
        Some((ProfileScope::Owner(id), _)) => Ok(id),
        Some((ProfileScope::Household, _)) => authority.sole_member().await.ok_or(NOT_ONE_MEMBER),
        _ => Err(NOT_ONE_MEMBER),
    }
}

/// A speaker resolver and a call's `_meta`, for the tools that act for the person speaking.
#[cfg(test)]
pub(crate) mod fakes {
    use super::*;
    use async_trait::async_trait;
    use pond_core::security::ports::policy::{PolicyDecision, PolicyMode};
    use pond_core::user_data::domain::session::IdentificationSource;

    /// Resolves every session to `scope`; `sole` is the household's only member, if it has one.
    pub(crate) struct FixedSpeaker {
        pub(crate) scope: Option<ProfileScope>,
        pub(crate) sole: Option<&'static str>,
    }

    #[async_trait]
    impl DraftAuthority for FixedSpeaker {
        async fn policy_mode(&self) -> PolicyMode {
            PolicyMode::Audit
        }
        async fn actor_for_engine_session(
            &self,
            _engine_session_id: &str,
        ) -> Option<(ProfileScope, IdentificationSource)> {
            self.scope
                .clone()
                .map(|scope| (scope, IdentificationSource::Explicit))
        }
        async fn sole_member(&self) -> Option<String> {
            self.sole.map(str::to_string)
        }
        async fn audit(&self, _s: &str, _a: &str, _d: &PolicyDecision) {}
    }

    pub(crate) fn meta() -> RequestMetaObject {
        let mut m = RequestMetaObject::new();
        m.0.insert(
            crate::session_meta::SESSION_ID_META_KEY.to_string(),
            serde_json::json!("engine-1"),
        );
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn meta_with(key: &str, value: &str) -> RequestMetaObject {
        let mut m = RequestMetaObject::new();
        m.0.insert(key.to_string(), Value::String(value.to_string()));
        m
    }

    /// A guest's leftover run has a conversation nobody is recorded in, as any household run does.
    #[tokio::test]
    async fn a_turn_held_as_nobodys_is_not_the_only_members() {
        for (scope, speaks) in [
            (ProfileScope::Household, Ok("grace".to_string())),
            (
                ProfileScope::Guest,
                Err("the speaker is not identified as one household member"),
            ),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "sched-left-1".to_string(),
                scope,
                ["giap-todo__todo"],
            );
            let _lease = turns.publish("engine-1", turn, Default::default());
            let authority = fakes::FixedSpeaker {
                scope: Some(ProfileScope::Household),
                sole: Some("grace"),
            };
            let speaker =
                speaking_member(Some(Arc::new(authority)), Some(turns), &fakes::meta()).await;
            assert_eq!(speaker, speaks);
        }
    }

    /// As when an unlinked phone claims its conversation for Grace while its turn still runs.
    #[tokio::test]
    async fn a_turn_held_as_nobodys_is_not_whoever_its_conversation_names() {
        let grace = || ProfileScope::Owner("grace".into());
        for (scope, from_visitor, speaks) in [
            (ProfileScope::Guest, true, false),
            (ProfileScope::Guest, false, false),
            (grace(), false, true),
            (grace(), true, true),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn("s", scope.clone(), ["giap-todo__todo"])
                .with_visitor(from_visitor);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let authority = fakes::FixedSpeaker {
                scope: Some(grace()),
                sole: None,
            };
            let speaker =
                speaking_member(Some(Arc::new(authority)), Some(turns), &fakes::meta()).await;
            let case = format!("{scope:?} visitor {from_visitor}");
            assert_eq!(speaker.ok().as_deref(), speaks.then_some("grace"), "{case}");
        }
    }

    /// A guest with a profile is a visitor though the pond knows them; a voice nobody recognises
    /// is not, though it is held as nobody's.
    #[test]
    fn a_visitors_turn_is_known_by_its_device_not_by_its_scope() {
        for (scope, from_visitor) in [
            (ProfileScope::Owner("ada".into()), true),
            (ProfileScope::Guest, true),
            (ProfileScope::Guest, false),
            (ProfileScope::Household, false),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "s",
                scope.clone(),
                ["giap-system__get_current_time"],
            )
            .with_visitor(from_visitor);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let read = turn_is_a_visitors(&fakes::meta(), Some(turns));
            assert_eq!(read, from_visitor, "{scope:?}");
        }
    }

    #[test]
    fn an_unknown_voice_is_someone_asking_whom_nothing_names() {
        let owner = || ProfileScope::Owner("ada".into());
        for (scope, from_visitor, unattended, unknown, households) in [
            (ProfileScope::Guest, false, false, true, false),
            (ProfileScope::Guest, true, false, false, false),
            (ProfileScope::Guest, false, true, false, false),
            (ProfileScope::Guest, true, true, false, false),
            (owner(), false, false, false, false),
            (owner(), true, false, false, false),
            (ProfileScope::Household, false, false, false, true),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "s",
                scope.clone(),
                ["giap-system__get_current_time"],
            )
            .with_visitor(from_visitor)
            .started_unattended(unattended);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let meta = fakes::meta();
            let case = format!("{scope:?} visitor {from_visitor} unattended {unattended}");
            assert_eq!(
                turn_is_an_unknown_voices(&meta, Some(turns.clone())),
                unknown,
                "{case}"
            );
            assert_eq!(
                turn_is_the_households(&meta, Some(turns.clone())),
                households,
                "{case}"
            );
            let elsewhere = meta_with(SESSION_ID_META_KEY, "engine-2");
            assert!(!turn_is_an_unknown_voices(&elsewhere, Some(turns.clone())));
            assert!(!turn_is_the_households(&elsewhere, Some(turns)));
        }
    }

    #[test]
    fn a_phones_place_is_read_from_its_own_live_turn_only() {
        let turns = Arc::new(TurnAuthorityRegistry::new());
        let turn = |place| {
            DelegationAuthority::for_turn("s", ProfileScope::Guest, ["giap-weather__x"])
                .with_device_place(place)
        };
        let place = DevicePlace::new(Some("Westlands, Nairobi"), None);
        let lease = turns.publish("engine-1", turn(place.clone()), Default::default());
        let _other = turns.publish("engine-2", turn(None), Default::default());

        let read = |meta: &RequestMetaObject| turn_place(meta, Some(turns.clone()));
        assert_eq!(read(&fakes::meta()), place);
        for elsewhere in ["engine-2", "engine-1-helper"] {
            assert_eq!(read(&meta_with(SESSION_ID_META_KEY, elsewhere)), None);
        }
        assert_eq!(read(&RequestMetaObject::new()), None);

        drop(lease);
        assert_eq!(read(&fakes::meta()), None, "an ended turn has no place");
    }

    #[test]
    fn a_schedules_turn_is_known_as_nobodys_question() {
        for unattended in [true, false] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn(
                "s",
                ProfileScope::Household,
                ["giap-weather__get_current_weather"],
            )
            .started_unattended(unattended);
            let _lease = turns.publish("engine-1", turn, Default::default());
            assert_eq!(turn_is_unattended(&fakes::meta(), Some(turns)), unattended);
        }
    }

    #[test]
    fn a_visitors_helper_is_known_as_one() {
        let turns = Arc::new(TurnAuthorityRegistry::new());
        for (helper, from_visitor) in [("engine-ada-help", true), ("engine-liz-help", false)] {
            let _bound = process_child_sessions()
                .bind(helper, "root", ProfileScope::Guest)
                .with_visitor(from_visitor);
            let meta = meta_with(SESSION_ID_META_KEY, helper);
            assert_eq!(
                turn_is_a_visitors(&meta, Some(turns.clone())),
                from_visitor,
                "{helper}"
            );
        }
    }

    #[test]
    fn an_unknown_follow_up_and_its_helper_are_known_as_one() {
        let grace = || ProfileScope::Owner("grace".into());
        for unknown in [true, false] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn("s", grace(), ["giap-device__x"])
                .with_unknown_follow_up(unknown);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let helper = format!("engine-grace-help-{unknown}");
            let _bound = process_child_sessions()
                .bind(&helper, "root", grace())
                .with_unknown_follow_up(unknown);
            for meta in [fakes::meta(), meta_with(SESSION_ID_META_KEY, &helper)] {
                let read = turn_is_an_unknown_follow_up(&meta, Some(turns.clone()));
                assert_eq!(read, unknown, "{meta:?}");
                assert!(!turn_is_an_unknown_voices(&meta, Some(turns.clone())));
            }
        }
    }

    #[test]
    fn reads_the_engine_key() {
        assert_eq!(
            session_from_meta(&meta_with(SESSION_ID_META_KEY, "20260805_7")),
            Some("20260805_7".to_string())
        );
    }

    #[test]
    fn matches_the_key_case_insensitively() {
        assert_eq!(
            session_from_meta(&meta_with("Agent-Session-Id", "20260805_7")),
            Some("20260805_7".to_string())
        );
    }

    #[test]
    fn blank_and_absent_are_both_none() {
        assert_eq!(
            session_from_meta(&meta_with(SESSION_ID_META_KEY, "   ")),
            None
        );
        assert_eq!(session_from_meta(&RequestMetaObject::new()), None);
        assert_eq!(session_from_meta(&meta_with("progressToken", "x")), None);
    }
}
