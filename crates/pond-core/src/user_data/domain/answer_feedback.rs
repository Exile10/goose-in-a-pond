//! What a member thought of an answer, and whether each tool call behind it worked. Collected
//! only: nothing trains on it, and it never reaches a prompt.

use serde::{Deserialize, Serialize};

use crate::user_data::domain::message_note::{Receipt, ReceiptOutcome};

/// Whether one tool call did what was asked. The tool's name only, never its arguments or result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub call_id: String,
    pub tool: String,
    /// The call did what was asked, which says nothing of whether the answer was right.
    pub worked: bool,
}

impl ToolOutcome {
    /// A call that ran but whose own receipt says the thing was not set did not work either.
    pub fn of(call_id: &str, tool: &str, failed: bool, receipt: Option<&Receipt>) -> Self {
        let not_set = receipt.is_some_and(|r| r.outcome == ReceiptOutcome::NotSet);
        Self {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            worked: !failed && !not_set,
        }
    }
}

/// How much of one member's feedback the pond holds, or has just erased.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackCounts {
    pub votes: u64,
    pub tool_outcomes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_worked_only_when_it_neither_failed_nor_left_the_thing_unset() {
        let set = Receipt::set("reminder", "Water the beans", None);
        let not_set = Receipt::not_set("reminder", "Water the beans", "That time has passed.");
        for (failed, receipt, worked) in [
            (false, None, true),
            (false, Some(&set), true),
            (true, None, false),
            (true, Some(&set), false),
            (false, Some(&not_set), false),
        ] {
            let outcome = ToolOutcome::of("c1", "giap-reminders__set_reminder", failed, receipt);
            assert_eq!(outcome.worked, worked, "failed {failed}, {receipt:?}");
            assert_eq!(outcome.call_id, "c1");
            assert_eq!(outcome.tool, "giap-reminders__set_reminder");
        }
    }
}
