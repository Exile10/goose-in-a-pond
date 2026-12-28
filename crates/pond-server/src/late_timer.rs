//! Says when the Pond itself was held up: a one-second timer that woke late.
//!
//! Every request shares the async runtime with this timer. When it wakes late, so did they, because
//! the processor was taken, memory was being swapped, or something blocked the runtime's threads.
//! Beside a `slow_response` line it tells a stalled Pond from one slow route.

use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_secs(1);
/// Ordinary scheduling is late by milliseconds.
const LATE_AFTER: Duration = Duration::from_millis(500);

/// How late a tick that took `elapsed` woke, when that is late enough to report.
fn late_by(elapsed: Duration) -> Option<Duration> {
    let late = elapsed.saturating_sub(TICK);
    (late > LATE_AFTER).then_some(late)
}

/// Watches for late wake-ups for as long as the Pond runs.
pub async fn run() -> std::convert::Infallible {
    loop {
        let started = Instant::now();
        tokio::time::sleep(TICK).await;
        if let Some(late) = late_by(started.elapsed()) {
            tracing::warn!(
                kind = "late_timer",
                late_ms = late.as_millis() as u64,
                "the pond was held up; every request waited at least this long"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_wake_up_over_half_a_second_late_is_reported() {
        assert_eq!(late_by(TICK), None);
        assert_eq!(late_by(Duration::from_millis(1500)), None);
        assert_eq!(
            late_by(Duration::from_millis(1501)),
            Some(Duration::from_millis(501))
        );
        assert_eq!(late_by(Duration::ZERO), None);
    }
}
