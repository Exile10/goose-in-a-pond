//! Starts the networking helper again when it exits by itself, waiting longer each time.
//!
//! Without this one crash cut off every phone away from home until the Pond was restarted. The
//! state stays `Unavailable` between tries, so `system_notices` still tells the household about an
//! outage that lasts.

use std::{sync::Arc, time::Duration};

use anyhow::Result;

use super::Runtime;

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How many restarts in a row did not last.
#[derive(Default)]
pub(super) struct Waits {
    tries: u32,
}

impl Waits {
    /// A helper that outlived the longest wait was working, so its exit starts a new count.
    fn exited_after(&mut self, lasted: Duration) {
        if lasted > LONGEST_WAIT {
            self.tries = 0;
        }
    }

    /// The number of the next try, from 1, and how long to wait before it.
    fn next(&mut self) -> (u32, Duration) {
        let wait = FIRST_WAIT
            .saturating_mul(2u32.saturating_pow(self.tries))
            .min(LONGEST_WAIT);
        self.tries = self.tries.saturating_add(1);
        (self.tries, wait)
    }
}

impl Runtime {
    /// Start the helper of `generation` again after it exited by itself, having run for `lasted`.
    /// Gives up once remote access is stopped, switched off or started by somebody else.
    pub(super) fn restart_after_exit(self: &Arc<Self>, generation: u64, lasted: Duration) {
        self.waits().exited_after(lasted);
        let runtime = self.clone();
        tokio::spawn(async move {
            loop {
                let (attempt, wait) = runtime.waits().next();
                tracing::info!(
                    kind = "remote_access_helper_restart_waiting",
                    attempt,
                    wait_secs = wait.as_secs(),
                    "the networking helper will be started again"
                );
                tokio::time::sleep(wait).await;
                match runtime.restart(generation).await {
                    Ok(true) => {
                        tracing::info!(
                            kind = "remote_access_helper_restarted",
                            attempt,
                            "started the networking helper again"
                        );
                        return;
                    }
                    Ok(false) => {
                        tracing::info!(
                            kind = "remote_access_helper_restart_dropped",
                            attempt,
                            "remote access was stopped or started meanwhile; no restart needed"
                        );
                        return;
                    }
                    Err(error) => tracing::warn!(
                        kind = "remote_access_helper_restart_failed",
                        attempt,
                        %error,
                        "could not start the networking helper again"
                    ),
                }
            }
        });
    }

    async fn restart(self: &Arc<Self>, generation: u64) -> Result<bool> {
        let config = self.config()?;
        if !config.enabled {
            return Ok(false);
        }
        self.launch(config, Some(generation)).await
    }

    fn waits(&self) -> std::sync::MutexGuard<'_, Waits> {
        self.restarts.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_double_to_a_minute_and_start_over_after_a_helper_that_worked() {
        let mut waits = Waits::default();
        let seconds: Vec<u64> = (0..8)
            .map(|_| {
                waits.exited_after(Duration::from_secs(5));
                waits.next().1.as_secs()
            })
            .collect();
        assert_eq!(seconds, [1, 2, 4, 8, 16, 32, 60, 60]);
        for _ in 0..100 {
            assert_eq!(waits.next().1, LONGEST_WAIT);
        }
        waits.exited_after(Duration::from_secs(3600));
        assert_eq!(waits.next(), (1, FIRST_WAIT));
    }
}
