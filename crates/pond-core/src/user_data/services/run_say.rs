//! Whose say work done with nobody present has: a schedule's run, a long task's, a job left waiting.

use crate::user_data::domain::profile::Role;
use crate::user_data::domain::schedule::{Schedule, TIMER_ID_PREFIX};
use crate::user_data::ports::profile::ProfileRepository;

/// Whose say a schedule's run has.
#[derive(Debug, PartialEq, Eq)]
pub enum RunSay {
    /// The household's. Named when a member it still has made it.
    Household { made_by: Option<String> },
    /// No more than a guest's: `made_by` is one now, has been removed, or cannot be read.
    Guests {
        made_by: Option<String>,
        role: Option<Role>,
    },
}

/// Whether work done for `member` is held to a guest's by the role they have now, so it reads no
/// camera event and no sensor history. One who is gone, or whose role cannot be read, is.
pub async fn held_to_a_guest(
    member: &str,
    members: Option<&(dyn ProfileRepository + Send + Sync)>,
) -> bool {
    let found = match members {
        Some(members) => members.get(member).await,
        None => Err(anyhow::anyhow!("no member store is installed")),
    };
    let role = match found {
        Ok(found) => found.map(|profile| profile.role),
        Err(e) => {
            tracing::warn!(error = %e, member, "could not read a member's role; holding their work to a guest's");
            None
        }
    };
    let held = matches!(role, None | Some(Role::Guest));
    if held {
        tracing::info!(
            target: "giap::trace",
            kind = "work_held_to_a_guest",
            member,
            ?role,
            "work done for a guest reads no camera event and no sensor history"
        );
    }
    held
}

/// The household's, which set `schedule` up, unless who made it is a guest now, whose run may do no
/// more than they may, or someone Goose could not recognise set or reworded it.
pub async fn say_of(
    schedule: &Schedule,
    members: Option<&(dyn ProfileRepository + Send + Sync)>,
) -> RunSay {
    // Before its maker: a stranger may have reworded what a member made.
    if schedule.by_unknown {
        tracing::info!(
            kind = "schedule_held_to_its_maker",
            schedule_id = %schedule.id,
            by = "unknown_voice",
            "a schedule nobody recognised set may do only what a guest may"
        );
        return RunSay::Guests {
            made_by: None,
            role: None,
        };
    }
    let Some(maker) = schedule.made_by.clone() else {
        return RunSay::Household { made_by: None };
    };
    let found = match members {
        Some(members) => members.get(&maker).await,
        None => Err(anyhow::anyhow!("no member store is installed")),
    };
    let role = match found {
        Ok(Some(member)) if member.role != Role::Guest => {
            return RunSay::Household {
                made_by: Some(maker),
            }
        }
        // The household's own outlives the member who made it. What was set as a timer has no
        // other keeper, and may have been a guest's, whether or not it repeats now.
        Ok(None) if !schedule.id.starts_with(TIMER_ID_PREFIX) => {
            return RunSay::Household { made_by: None };
        }
        Ok(found) => found.map(|member| member.role),
        Err(e) => {
            tracing::warn!(error = %e, schedule_id = %schedule.id, "could not read who made this schedule");
            None
        }
    };
    tracing::info!(
        kind = "schedule_held_to_its_maker",
        schedule_id = %schedule.id,
        made_by = %maker,
        ?role,
        "a schedule's run may do only what its maker may"
    );
    RunSay::Guests {
        made_by: Some(maker),
        role,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_data::domain::profile::CreateProfileRequest;
    use crate::user_data::mocks::mock_profile::MockProfileRepository;

    #[tokio::test]
    async fn work_is_held_to_a_guest_by_the_role_its_member_has_now() {
        let members = MockProfileRepository::new();
        let ada = members
            .create(CreateProfileRequest {
                display_name: "Ada".into(),
                avatar_emoji: String::new(),
            })
            .await
            .unwrap()
            .id;

        assert!(!held_to_a_guest(&ada, Some(&members)).await);
        members.set_role(&ada, Role::Guest, None).await.unwrap();
        assert!(held_to_a_guest(&ada, Some(&members)).await);
        members.set_role(&ada, Role::Member, None).await.unwrap();
        assert!(!held_to_a_guest(&ada, Some(&members)).await);

        assert!(held_to_a_guest("removed", Some(&members)).await);
        assert!(
            held_to_a_guest(&ada, None).await,
            "nobody can say who she is"
        );
    }

    #[tokio::test]
    async fn what_an_unknown_voice_set_or_reworded_has_a_guests_say_whoever_made_it() {
        let members = MockProfileRepository::new();
        let grace = members
            .create(CreateProfileRequest {
                display_name: "Grace".into(),
                avatar_emoji: String::new(),
            })
            .await
            .unwrap()
            .id;
        members.set_role(&grace, Role::Member, None).await.unwrap();
        for made_by in [None, Some(grace)] {
            let mut schedule: Schedule = serde_json::from_value(serde_json::json!({
                "id": "s", "label": "Lights", "cron": "0 0 3 * * *", "timezone": "UTC",
                "kind": {"type": "agent_prompt", "prompt": "Turn the lights on"},
                "paused": false, "currently_running": false, "last_run": null, "next_run": null,
                "created_at": "2026-12-28T00:00:00Z", "made_by": made_by,
            }))
            .unwrap();
            assert_eq!(
                say_of(&schedule, Some(&members)).await,
                RunSay::Household {
                    made_by: made_by.clone()
                }
            );
            schedule.by_unknown = true;
            assert_eq!(
                say_of(&schedule, Some(&members)).await,
                RunSay::Guests {
                    made_by: None,
                    role: None
                },
                "{made_by:?}"
            );
        }
    }
}
