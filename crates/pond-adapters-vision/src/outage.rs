//! A stream that is gone for now, so its loss and its return are each logged once however many
//! tries lie between them, and a new reason for it is still said.

use std::time::{Duration, Instant};

/// The most reasons one outage says, so an error that is worded differently each time cannot
/// bring the repeats back.
const MAX_REASONS: usize = 5;

/// One stream's current outage, if it has one.
#[derive(Debug, Default)]
pub(crate) struct Outage {
    since: Option<Instant>,
    failures: u32,
    /// Failures since the last try worth making at once; the wait grows with these.
    in_a_row: u32,
    reasons: Vec<String>,
}

/// An outage that is over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Recovery {
    pub gone_secs: u64,
    pub failures: u32,
}

impl Outage {
    /// Counts a failed try. True when `reason` is new to this outage, which is worth a warning:
    /// the first failure, or a camera that is on again and now refuses the password.
    pub fn failed(&mut self, reason: &str) -> bool {
        self.since.get_or_insert_with(Instant::now);
        self.failures = self.failures.saturating_add(1);
        self.in_a_row = self.in_a_row.saturating_add(1);
        let reason = without_addresses(reason);
        let new = self.reasons.len() < MAX_REASONS && !self.reasons.contains(&reason);
        if new {
            self.reasons.push(reason);
        }
        new
    }

    pub fn is_on(&self) -> bool {
        self.failures > 0
    }

    /// How long the stream has been gone; zero when it is not.
    pub fn lasted(&self) -> Duration {
        self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Something changed for the better, such as the camera being plugged in: the waits begin
    /// again from the shortest, and the outage itself goes on.
    pub fn begin_waits_again(&mut self) {
        self.in_a_row = 0;
    }

    /// The wait before the next try: `min`, doubled for each failure after the first, up to `max`.
    pub fn wait(&self, min: Duration, max: Duration) -> Duration {
        let doublings = self.in_a_row.saturating_sub(1);
        min.saturating_mul(2u32.saturating_pow(doublings)).min(max)
    }

    /// Ends the outage: `None` when the stream was not gone.
    pub fn over(&mut self) -> Option<Recovery> {
        let Outage {
            since, failures, ..
        } = std::mem::take(self);
        since.map(|since| Recovery {
            gone_secs: since.elapsed().as_secs(),
            failures,
        })
    }
}

/// `reason` without the memory addresses ffmpeg names its parts by (`[tcp @ 0x5581]`), which
/// differ from one run to the next.
fn without_addresses(reason: &str) -> String {
    reason
        .split_whitespace()
        .filter(|word| !word.starts_with("0x"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_reason_is_news_once_and_only_so_many_are() {
        let mut outage = Outage::default();
        assert!(outage.failed("[tcp @ 0x5581] Connection refused"));
        assert!(!outage.failed("[tcp @ 0x77aa] Connection refused"));
        assert!(outage.failed("401 Unauthorized"));
        assert!(!outage.failed("[tcp @ 0x1] Connection refused"));
        let said = (0..50)
            .filter(|n| outage.failed(&format!("odd {n}")))
            .count();
        assert_eq!(said, MAX_REASONS - 2);
        outage.over();
        assert!(outage.failed("401 Unauthorized"));
    }

    #[test]
    fn only_the_first_failure_and_the_return_are_news() {
        let mut outage = Outage::default();
        assert_eq!(
            outage.over(),
            None,
            "a stream that never failed is not back"
        );
        assert!(outage.failed("off"));
        assert!(!outage.failed("off"));
        assert!(!outage.failed("off"));
        assert!(outage.is_on());
        assert_eq!(outage.over().map(|r| r.failures), Some(3));
        assert!(!outage.is_on());
        assert_eq!(outage.over(), None);
        assert!(outage.failed("off"), "the next loss is news again");
    }

    #[test]
    fn the_wait_doubles_to_its_ceiling_and_starts_over_after_a_return() {
        let (min, max) = (Duration::from_secs(10), Duration::from_secs(60));
        let mut outage = Outage::default();
        let mut waits = Vec::new();
        for _ in 0..5 {
            outage.failed("off");
            waits.push(outage.wait(min, max).as_secs());
        }
        assert_eq!(waits, [10, 20, 40, 60, 60]);
        for _ in 0..100 {
            outage.failed("off");
        }
        assert_eq!(
            outage.wait(min, max),
            max,
            "a long outage does not overflow"
        );
        outage.begin_waits_again();
        assert!(!outage.failed("off"), "the same outage, so no news");
        assert_eq!(outage.wait(min, max), min);
        assert_eq!(outage.over().map(|r| r.failures), Some(106));
        outage.failed("off");
        assert_eq!(outage.wait(min, max), min);
    }
}
