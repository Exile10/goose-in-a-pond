//! Whose say a schedule's run has, when nobody is present to ask.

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

/// The household's, which set `schedule` up, unless who made it is a guest now, whose run may do no
/// more than they may.
pub async fn say_of(
    schedule: &Schedule,
    members: Option<&(dyn ProfileRepository + Send + Sync)>,
) -> RunSay {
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
