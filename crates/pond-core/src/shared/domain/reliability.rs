//! How dependably the pond has reached people and answered them over a period, in the terms a
//! person would use: did a notice arrive, did a message get a reply, is a phone still around.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::mcp::domain::notice_delivery::DeliveryTotals;
use crate::mcp::domain::system_notice::about;

/// `kind` of the event-log line every power or internet cut leaves, whether or not the household
/// wants system notices. Beside it, `notice` is [`OutageKind::notice_kind`], [`OUTAGE_END`] when it
/// ended, and `lasted_secs` how long it lasted, when that is known.
pub const OUTAGE_RECORD: &str = "pond_outage";

/// When a cut ended, in Unix seconds, on its event-log line and in its notice's data. The time
/// either row was written is no substitute: a board with no real-time clock starts hours behind.
/// A notice raised before the end was known holds null here. Rows from before 2026-12-24 have none.
pub const OUTAGE_END: &str = "ended_at_unix";

/// A cut as the remote-access coordinator timed it, on its own clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutTimes {
    pub ended_at: DateTime<Utc>,
    pub lasted: Duration,
}

/// What went away: the home's power, or the Pond's way to the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutageKind {
    Power,
    Internet,
}

impl OutageKind {
    pub const ALL: [Self; 2] = [Self::Power, Self::Internet];

    /// The `data.kind` of the notice that tells the household of one.
    pub fn notice_kind(self) -> &'static str {
        match self {
            Self::Power => "pond_lost_power",
            Self::Internet => "pond_lost_internet",
        }
    }

    pub fn from_notice_kind(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.notice_kind() == kind)
    }
}

/// One power or internet cut that is over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastOutage {
    pub kind: OutageKind,
    /// When it ended: the host coming back up after a power cut, the coordinator hearing from the
    /// Pond again after an internet one. By the coordinator's clock when it timed the cut, else by
    /// the Pond's own once that is synchronised. A cut from before 2026-12-24 has only the time its
    /// notice was raised, by a clock that may have been behind by as long as the Pond was off.
    pub ended_at: DateTime<Utc>,
    /// How long it lasted, when the remote-access coordinator timed it.
    pub lasted_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TurnTotals {
    /// Messages people sent.
    pub asked: u64,
    /// Those with a reply stored after them.
    pub answered: u64,
}

impl TurnTotals {
    pub fn unanswered(&self) -> u64 {
        self.asked.saturating_sub(self.answered)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PhoneTotals {
    /// Phones with a live pairing.
    pub paired: u64,
    /// Of those, a test harness's.
    pub test: u64,
    /// Of those, not seen for longer than the household's limit, so no longer notified.
    pub unseen: u64,
    /// Of those, registered for push, so a wake can be sent at all.
    pub with_push_token: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReliabilityReport {
    pub days: u32,
    /// The power and internet cuts that ended in the period, newest first.
    pub outages: Vec<PastOutage>,
    pub notices: DeliveryTotals,
    pub turns: TurnTotals,
    pub phones: PhoneTotals,
    /// Times the pond was told to stop.
    pub stops: u64,
    /// Whether this pond has a key to wake Android phones with.
    pub android_push_key: bool,
    /// Whether this pond has a key to wake iPhones with.
    pub apple_push_key: bool,
}

impl ReliabilityReport {
    /// The report as a person reads it in a terminal, one fact a line.
    pub fn lines(&self) -> Vec<String> {
        let n = &self.notices;
        let within = match n.percent_within_a_minute() {
            Some(percent) => format!("{} ({percent}%)", n.fetched_within_a_minute),
            None => "0".to_string(),
        };
        let key = |present: bool| if present { "present" } else { "MISSING" };
        let mut lines = vec![
            format!("Last {} days", self.days),
            String::new(),
            "Power and internet".to_string(),
        ];
        if self.outages.is_empty() {
            lines.push("  no cuts".to_string());
        }
        lines.extend(self.outages.iter().map(|cut| {
            let what = match cut.kind {
                OutageKind::Power => "lost power",
                OutageKind::Internet => "lost the internet",
            };
            let length = match cut.lasted_secs {
                Some(secs) => format!(", after {}", about(Duration::from_secs(secs))),
                None => String::new(),
            };
            let back = cut.ended_at.format("%Y-%m-%d %H:%M UTC");
            format!("  {what:<25}back {back}{length}")
        }));
        lines.extend([
            String::new(),
            "Notices".to_string(),
            format!("  queued for phones        {}", n.queued),
            format!("  push wake sent           {}", n.woken),
            format!("  fetched by the phone     {}", n.fetched),
            format!("  fetched within a minute  {within}"),
            format!("  fetched after an hour    {}", n.fetched_after_an_hour),
            format!("  never fetched            {}", n.never_fetched()),
            format!("  shown, as the phone said {}", n.shown),
            format!("  opened                   {}", n.opened),
            format!("  said aloud instead       {}", n.spoken),
            String::new(),
            "Messages".to_string(),
            format!("  sent by people           {}", self.turns.asked),
            format!("  answered                 {}", self.turns.answered),
            format!("  left without a reply     {}", self.turns.unanswered()),
            String::new(),
            "Phones".to_string(),
            format!("  paired                   {}", self.phones.paired),
            format!("  registered for push      {}", self.phones.with_push_token),
            format!("  unseen past the limit    {}", self.phones.unseen),
            format!("  test devices             {}", self.phones.test),
            String::new(),
            "Pond".to_string(),
            format!("  stops                    {}", self.stops),
            format!("  Android push key         {}", key(self.android_push_key)),
            format!("  Apple push key           {}", key(self.apple_push_key)),
        ]);
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_says_what_share_arrived_and_which_key_is_missing() {
        let report = ReliabilityReport {
            days: 7,
            notices: DeliveryTotals {
                queued: 40,
                fetched: 30,
                fetched_within_a_minute: 10,
                ..DeliveryTotals::default()
            },
            turns: TurnTotals {
                asked: 20,
                answered: 19,
            },
            android_push_key: true,
            ..ReliabilityReport::default()
        };
        let lines = report.lines().join("\n");
        assert!(
            lines.contains("fetched within a minute  10 (25%)"),
            "{lines}"
        );
        assert!(lines.contains("never fetched            10"), "{lines}");
        assert!(lines.contains("left without a reply     1"), "{lines}");
        assert!(
            lines.contains("Android push key         present"),
            "{lines}"
        );
        assert!(
            lines.contains("Apple push key           MISSING"),
            "{lines}"
        );
        assert!(lines.contains("Power and internet\n  no cuts"), "{lines}");
    }

    #[test]
    fn the_report_names_each_cut_with_when_it_ended_and_how_long_it_lasted() {
        let ended_at = "2026-12-24T07:12:00Z".parse().unwrap();
        let report = ReliabilityReport {
            days: 7,
            outages: vec![
                PastOutage {
                    kind: OutageKind::Power,
                    ended_at,
                    lasted_secs: Some(7_200),
                },
                PastOutage {
                    kind: OutageKind::Internet,
                    ended_at,
                    lasted_secs: None,
                },
            ],
            ..ReliabilityReport::default()
        };
        let lines = report.lines();
        assert_eq!(
            lines[2..5],
            [
                "Power and internet",
                "  lost power               back 2026-12-24 07:12 UTC, after about 2 hours",
                "  lost the internet        back 2026-12-24 07:12 UTC",
            ]
        );
        assert_eq!(
            serde_json::to_value(&report).unwrap()["outages"],
            serde_json::json!([
                {"kind": "power", "ended_at": "2026-12-24T07:12:00Z", "lasted_secs": 7200},
                {"kind": "internet", "ended_at": "2026-12-24T07:12:00Z", "lasted_secs": null},
            ])
        );
    }
}
