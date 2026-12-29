//! Who a chat call is for: the member speaking, else whoever made the schedule whose run it is. A
//! run has nobody present, so its turn reads as an unidentified speaker's, and what it makes or
//! changes would otherwise be the household's whoever set it.

use std::sync::Arc;

use pond_core::security::ports::draft_authority::DraftAuthority;
use pond_core::shared::services::child_sessions::ChildSessionRegistry;
use pond_core::shared::services::long_task_runner::LONG_TASK_SESSION_PREFIX;
use pond_core::shared::services::turn_authority::TurnAuthorityRegistry;
use pond_core::user_data::domain::profile::{Profile, ProfileScope, Role};
use pond_core::user_data::domain::schedule::Schedule;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::ports::scheduler::SchedulerPort;
use pond_core::user_data::services::proactive_review::REVIEW_SESSION_PREFIX;
use pond_core::user_data::services::run_say::{say_of, RunSay};
use rmcp::model::RequestMetaObject;
use rmcp::service::RequestContext;
use rmcp::RoleServer;

use crate::session_meta::SCHEDULE_SESSION_PREFIX;
use crate::Dep;

/// Whom a run acts as over devices, and their household role.
fn acts_as(say: RunSay) -> (ProfileScope, Option<Role>) {
    match say {
        RunSay::Household { .. } => (ProfileScope::Household, Some(Role::Owner)),
        RunSay::Guests {
            made_by: Some(maker),
            role,
        } => (ProfileScope::Owner(maker), role),
        RunSay::Guests { made_by: None, .. } => (ProfileScope::Guest, None),
    }
}

/// Whom a call acts as over devices, and their household role: carried by a direct dispatch, else
/// read from the turn behind the call. A schedule's run has nobody present, so it has the say of
/// whoever made it, in a home of one too: what a guest left there is not the household's.
pub(crate) async fn device_caller(
    ctx: &RequestContext<RoleServer>,
    turns: Option<Arc<TurnAuthorityRegistry>>,
    children: &ChildSessionRegistry,
    members: &(dyn ProfileRepository + Send + Sync),
    scheduler: Option<&dyn SchedulerPort>,
) -> (ProfileScope, Option<Role>) {
    if let Some(run) = crate::session_meta::scheduled_run(&ctx.meta, turns.clone()) {
        let nobodys = crate::session_meta::turn_is_nobodys(&ctx.meta, turns);
        return acts_as(run_say(&run, nobodys, scheduler, Some(members)).await);
    }
    let scope = crate::session_meta::caller_scope(ctx, turns, children, members).await;
    let role = crate::session_meta::caller_role(ctx, &scope, members).await;
    (scope, role)
}

/// Whose say the run in session `run` has: the household's, which set it up, unless who made it is
/// a guest now, whose run may do no more than they may. `nobodys` is whether its turn is held
/// as nobody's, which decides for a schedule removed since: the run keeps the household's say in a
/// home of one, and is held as a guest's in a home of several, where every run's turn is nobody's.
async fn run_say(
    run: &str,
    nobodys: bool,
    scheduler: Option<&dyn SchedulerPort>,
    members: Option<&(dyn ProfileRepository + Send + Sync)>,
) -> RunSay {
    let nobody_known = RunSay::Guests {
        made_by: None,
        role: None,
    };
    match schedule_of(run, scheduler).await {
        Ok(Some(schedule)) => say_of(&schedule, members).await,
        // The pond's own work has no schedule behind it. One somebody named like it has.
        Ok(None)
            if [LONG_TASK_SESSION_PREFIX, REVIEW_SESSION_PREFIX]
                .iter()
                .any(|own_work| run.starts_with(own_work)) =>
        {
            RunSay::Household { made_by: None }
        }
        Ok(None) if !nobodys => {
            tracing::info!(
                run,
                "this run's schedule was removed as it ran; it keeps the household's say"
            );
            RunSay::Household { made_by: None }
        }
        Ok(None) => {
            tracing::warn!(
                run,
                "no schedule is behind this run; holding it as a guest's"
            );
            nobody_known
        }
        Err(e) => {
            tracing::warn!(error = %e, run, "schedules unreadable; holding this run as a guest's");
            nobody_known
        }
    }
}

/// The schedule behind the run session `sched-{id}-{when}`.
async fn schedule_of(
    run: &str,
    scheduler: Option<&dyn SchedulerPort>,
) -> anyhow::Result<Option<Schedule>> {
    let Some(scheduler) = scheduler else {
        return Ok(None);
    };
    let schedules = scheduler.list_tasks().await?;
    Ok(schedules
        .into_iter()
        .filter(|s| run.starts_with(&format!("{SCHEDULE_SESSION_PREFIX}{}-", s.id)))
        // One id may start another; the longest is the one that ran.
        .max_by_key(|s| s.id.len()))
}

/// Who is recorded as having made a schedule or a timer; see [`Asker::maker`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Maker {
    pub(crate) id: Option<String>,
    /// Someone Goose could not recognise, so what they make is held as theirs:
    /// [`Schedule::by_unknown`].
    pub(crate) by_unknown: bool,
}

/// What tells who a chat call is for.
#[derive(Clone)]
pub(crate) struct Asker {
    pub(crate) authority: Dep<dyn DraftAuthority>,
    /// The members, to know a guest and to name who made a schedule.
    pub(crate) members: Dep<dyn ProfileRepository + Send + Sync>,
    pub(crate) scheduler: Dep<dyn SchedulerPort>,
    /// Live turns by engine session; `None` reads the registry installed with the orchestrator.
    pub(crate) turns: Option<Arc<TurnAuthorityRegistry>>,
}

impl Asker {
    /// Reads the process-wide slots startup installs.
    pub(crate) fn installed() -> Self {
        Self {
            authority: Dep::Installed(crate::speaker_authority),
            members: Dep::Installed(crate::memory::installed_members),
            scheduler: Dep::Installed(crate::schedule::installed_scheduler),
            turns: None,
        }
    }

    /// The member speaking, or why there is none.
    pub(crate) async fn speaker(&self, meta: &RequestMetaObject) -> Result<String, &'static str> {
        crate::session_meta::speaking_member(self.authority.get(), self.turns.clone(), meta).await
    }

    /// The run this call belongs to, or `None` when it is no schedule's.
    async fn run(&self, meta: &RequestMetaObject) -> Option<RunSay> {
        let run = crate::session_meta::scheduled_run(meta, self.turns.clone())?;
        let nobodys = crate::session_meta::turn_is_nobodys(meta, self.turns.clone());
        let (scheduler, members) = (self.scheduler.get(), self.members.get());
        Some(run_say(&run, nobodys, scheduler.as_deref(), members.as_deref()).await)
    }

    /// Who is recorded as having made what this call makes: the maker of the schedule whose run it
    /// is, else the member speaking. When nobody is identified it is the household's in a turn that
    /// is, and otherwise held as an unknown voice's: anyone may have asked for it. `Err` is the
    /// reply for a run whose maker cannot be told, or what it made would have more say than the
    /// run does.
    pub(crate) async fn maker(&self, meta: &RequestMetaObject) -> Result<Maker, &'static str> {
        match self.run(meta).await {
            Some(RunSay::Guests { made_by: None, .. }) => {
                tracing::info!(
                    kind = "schedule_refused",
                    "a run whose maker cannot be told tried to set a schedule or timer"
                );
                Err("Nothing was set: the Pond could not tell who set up the task that asked.")
            }
            Some(RunSay::Guests { made_by, .. } | RunSay::Household { made_by }) => Ok(Maker {
                id: made_by,
                by_unknown: false,
            }),
            None => match self.speaker(meta).await {
                Ok(member) => Ok(Maker {
                    id: Some(member),
                    by_unknown: false,
                }),
                Err(why) => {
                    let by_unknown =
                        !crate::session_meta::turn_is_the_households(meta, self.turns.clone());
                    tracing::debug!(why, by_unknown, "a schedule made in chat names no maker");
                    Ok(Maker {
                        id: None,
                        by_unknown,
                    })
                }
            },
        }
    }

    /// Whether someone Goose cannot recognise is asking; see
    /// [`crate::session_meta::turn_is_an_unknown_voices`].
    pub(crate) fn is_an_unknown_voice(&self, meta: &RequestMetaObject) -> bool {
        crate::session_meta::turn_is_an_unknown_voices(meta, self.turns.clone())
    }

    /// Whether a voice Goose did not recognise is asking in a member's conversation; see
    /// [`crate::session_meta::turn_is_an_unknown_follow_up`].
    pub(crate) fn is_an_unknown_follow_up(&self, meta: &RequestMetaObject) -> bool {
        crate::session_meta::turn_is_an_unknown_follow_up(meta, self.turns.clone())
    }

    /// Whether this is known to be a guest's call: one speaking, or a run held as a guest's. A
    /// voice or phone nobody recognises is not one: it may be any member.
    pub(crate) async fn is_a_guest(&self, meta: &RequestMetaObject) -> bool {
        if let Some(say) = self.run(meta).await {
            return matches!(say, RunSay::Guests { .. });
        }
        match self.speaker(meta).await {
            Ok(speaker) => self
                .member(Some(&speaker))
                .await
                .is_some_and(|member| member.role == Role::Guest),
            Err(_) => false,
        }
    }

    /// The reply when a guest, or someone Goose cannot recognise, asks to change a setting of the
    /// home; `None` for anyone else. A guest's own conversation is refused as theirs whoever goes
    /// on in it: saying the wake word again would not help them.
    pub(crate) async fn why_not_a_setting(
        &self,
        meta: &RequestMetaObject,
        tool: &'static str,
    ) -> Option<&'static str> {
        let (by, why) = if self.is_an_unknown_voice(meta) {
            (
                "unknown_voice",
                "Nothing was changed: I don't recognise who is asking, so I can't change this \
                 home's settings. A member can, in the app.",
            )
        } else if self.is_a_guest(meta).await {
            (
                "guest",
                "Nothing was changed: guests can't change this home's settings. A member can.",
            )
        } else if self.is_an_unknown_follow_up(meta) {
            (
                "unknown_follow_up",
                "Nothing was changed: I didn't recognise your voice that time. Say the wake word \
                 and ask again, or change it in the app.",
            )
        } else {
            return None;
        };
        tracing::info!(
            kind = "setting_refused",
            tool,
            by,
            "refused someone who asked to change a setting of the home in chat"
        );
        Some(why)
    }

    pub(crate) async fn member(&self, id: Option<&str>) -> Option<Profile> {
        match self.members.get()?.get(id?).await {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(%error, "could not read a member; not treating them as the owner");
                None
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fakes {
    use super::*;
    use crate::session_meta::fakes::FixedSpeaker;
    use pond_core::user_data::domain::profile::CreateProfileRequest;
    use pond_core::user_data::mocks::mock_profile::MockProfileRepository;

    /// Every call is a member's who has `role`.
    pub(crate) async fn asked_by(role: Role) -> Asker {
        let members = Arc::new(MockProfileRepository::new());
        let request = CreateProfileRequest {
            display_name: "Ada".into(),
            avatar_emoji: "duck".into(),
        };
        let id = members.create(request).await.unwrap().id;
        members.set_role(&id, role, None).await.unwrap();
        Asker {
            authority: Dep::Fixed(Some(Arc::new(FixedSpeaker {
                scope: Some(ProfileScope::Owner(id)),
                sole: None,
            }))),
            members: Dep::Fixed(Some(members)),
            ..Asker::installed()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_meta::fakes::{meta, FixedSpeaker};
    use pond_core::shared::domain::orchestration::DelegationAuthority;
    use pond_core::user_data::mocks::mock_profile::MockProfileRepository;

    /// Who is recorded for a call in a turn at `scope`, a visitor's or not, whose conversation is
    /// `row`'s.
    async fn made_in(scope: ProfileScope, from_visitor: bool, row: ProfileScope) -> Maker {
        let turns = Arc::new(TurnAuthorityRegistry::new());
        let turn = DelegationAuthority::for_turn("s", scope, ["giap-schedule__set_timer"])
            .with_visitor(from_visitor);
        let _lease = turns.publish("engine-1", turn, Default::default());
        asker(row, Some(turns)).maker(&meta()).await.unwrap()
    }

    fn asker(row: ProfileScope, turns: Option<Arc<TurnAuthorityRegistry>>) -> Asker {
        Asker {
            authority: Dep::Fixed(Some(Arc::new(FixedSpeaker {
                scope: Some(row),
                sole: None,
            }))),
            members: Dep::Fixed(Some(Arc::new(MockProfileRepository::new()))),
            scheduler: Dep::Fixed(None),
            turns,
        }
    }

    #[tokio::test]
    async fn what_nobody_is_known_to_ask_for_is_held_unless_the_turn_is_the_households() {
        let grace = || ProfileScope::Owner("grace".into());
        let unknown = Maker {
            id: None,
            by_unknown: true,
        };
        let household = Maker {
            id: None,
            by_unknown: false,
        };
        let hers = Maker {
            id: Some("grace".into()),
            by_unknown: false,
        };
        for from_visitor in [false, true] {
            // Her conversation too, but the turn does not know who is speaking now.
            for row in [ProfileScope::Guest, grace()] {
                let made = made_in(ProfileScope::Guest, from_visitor, row.clone()).await;
                assert_eq!(made, unknown, "visitor {from_visitor} in {row:?}");
            }
        }
        assert_eq!(
            made_in(ProfileScope::Household, false, ProfileScope::Household).await,
            household
        );
        assert_eq!(made_in(grace(), false, grace()).await, hers);

        let ended = asker(
            ProfileScope::Guest,
            Some(Arc::new(TurnAuthorityRegistry::new())),
        );
        assert_eq!(ended.maker(&meta()).await.unwrap(), unknown);
    }

    #[tokio::test]
    async fn a_run_makes_for_the_household_unless_an_unknown_voice_set_it() {
        use crate::schedule::private_reminder_tests::Stored;
        for (by_unknown, made) in [(false, true), (true, false)] {
            let mut lights = crate::device_control::tests::schedule("lights", None);
            lights.by_unknown = by_unknown;
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let tools = ["giap-schedule__set_timer"];
            let run = "sched-lights-1794700000";
            let turn = DelegationAuthority::for_turn(run, ProfileScope::Guest, tools)
                .started_unattended(true);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let mut asker = asker(ProfileScope::Guest, Some(turns));
            let stored = Stored(std::sync::Mutex::new(vec![lights]));
            asker.scheduler = Dep::Fixed(Some(Arc::new(stored)));

            let maker = asker.maker(&meta()).await;
            assert_eq!(maker.is_ok(), made, "{maker:?}");
            if let Ok(maker) = maker {
                assert_eq!((maker.id, maker.by_unknown), (None, false));
            }
            assert_eq!(asker.is_a_guest(&meta()).await, by_unknown);
            let refused = asker.why_not_a_setting(&meta(), "a_tool").await;
            assert_eq!(refused.is_some(), by_unknown);
        }
    }

    #[tokio::test]
    async fn an_unknown_voice_changes_no_setting_and_a_member_does() {
        let grace = ProfileScope::Owner("grace".into());
        for (scope, refused) in [
            (ProfileScope::Guest, true),
            (ProfileScope::Household, false),
            (grace, false),
        ] {
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let turn = DelegationAuthority::for_turn("s", scope.clone(), ["giap-device__x"]);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let why = asker(scope.clone(), Some(turns))
                .why_not_a_setting(&meta(), "a_tool")
                .await;
            assert_eq!(why.is_some(), refused, "{scope:?}: {why:?}");
            if let Some(why) = why {
                assert!(why.contains("don't recognise who is asking"), "{why}");
            }
        }
    }

    #[tokio::test]
    async fn an_unknown_follow_up_changes_no_setting_and_the_next_known_one_does() {
        let turns = Arc::new(TurnAuthorityRegistry::new());
        let grace = || ProfileScope::Owner("grace".into());
        let asker = asker(grace(), Some(turns.clone()));
        for unknown in [true, false] {
            let turn = DelegationAuthority::for_turn("s", grace(), ["giap-device__x"])
                .with_unknown_follow_up(unknown);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let why = asker.why_not_a_setting(&meta(), "a_tool").await;
            assert_eq!(why.is_some(), unknown, "{why:?}");
            if let Some(why) = why {
                assert!(why.contains("Say the wake word"), "{why}");
            }
            // What else it asks for is still hers.
            let hers = Maker {
                id: Some("grace".into()),
                by_unknown: false,
            };
            assert_eq!(asker.maker(&meta()).await.unwrap(), hers);
        }
    }

    #[tokio::test]
    async fn a_guests_conversation_is_refused_as_theirs_whoever_goes_on_in_it() {
        let turns = Arc::new(TurnAuthorityRegistry::new());
        let brian = ProfileScope::Owner("brian".into());
        let turn = DelegationAuthority::for_turn("s", brian, ["giap-device__x"])
            .with_unknown_follow_up(true);
        let _lease = turns.publish("engine-1", turn, Default::default());
        let mut asker = fakes::asked_by(Role::Guest).await;
        asker.turns = Some(turns);
        let why = asker.why_not_a_setting(&meta(), "a_tool").await.unwrap();
        assert!(why.contains("guests can't"), "{why}");
    }
}
