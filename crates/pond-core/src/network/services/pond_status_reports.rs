//! Sends the Pond's status reports on their schedule, settles the power-loss notice and hands over
//! internet cuts the coordinator timed, and the end of a power cut whose notice went without it.
//! The decisions are [`pond_status`](crate::network::domain::pond_status)'s; this drives them
//! through the [`PondStatusReporter`] port. `serve` calls [`PondStatusReports::tick`] every
//! [`TICK`] and [`PondStatusReports::going_down`] on its graceful stop.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::network::domain::pond_status::{
    report, CoordinatorView, Due, HostReading, InternetCuts, PowerNotice, PreviousRun, ReportKind,
    ReportSchedule, StopReason, RETRY_CEILING,
};
use crate::network::ports::pond_status_reporter::PondStatusReporter;
use crate::shared::domain::reliability::{CutTimes, OutageKind, PastOutage};

/// How often `serve` should call [`PondStatusReports::tick`]: the shortest retry wait.
pub const TICK: Duration = crate::network::domain::pond_status::RETRY_FLOOR;

/// How long a power cut that the host's own clock could already date still waits for the
/// coordinator to time it. The two become possible together, when the home's internet returns, and
/// the next report can be [`RETRY_CEILING`] away.
const COORDINATOR_GRACE: Duration = RETRY_CEILING.saturating_mul(2);

/// The Pond's reports to the coordinator for one run of the process.
pub struct PondStatusReports {
    reporter: Arc<dyn PondStatusReporter>,
    run: String,
    schedule: Mutex<Settling>,
}

struct Settling {
    schedule: ReportSchedule,
    /// The coordinator's answer to `booted`, once it arrived.
    booted_answer: Option<CoordinatorView>,
    cuts: InternetCuts,
    /// An internet cut the coordinator timed that has not been handed to the caller yet.
    untold_cut: Option<CutTimes>,
    undated_cut: Option<UndatedCut>,
    /// A report is on its way; the lock is not held while it is, so `going_down` is never kept waiting.
    in_flight: bool,
}

/// A power cut announced without its times: nobody could say yet when it ended.
#[derive(Default)]
struct UndatedCut {
    /// Since when the host's clock has been right, once it is.
    clock_right_since: Option<Instant>,
}

impl PondStatusReports {
    /// Reports for the run named `run` (16 to 80 letters, digits, `-` or `_`), which started at
    /// `started` after `previous`.
    pub fn new(
        reporter: Arc<dyn PondStatusReporter>,
        run: String,
        previous: PreviousRun,
        started: Instant,
    ) -> Self {
        Self {
            reporter,
            run,
            schedule: Mutex::new(Settling {
                schedule: ReportSchedule::new(previous, started),
                booted_answer: None,
                cuts: InternetCuts::default(),
                untold_cut: None,
                undated_cut: None,
                in_flight: false,
            }),
        }
    }

    /// Sends the report due at `now`, if one is, and returns the power-loss notice once it is
    /// ready to announce.
    pub async fn tick(&self, reading: &HostReading, now: Instant) -> Option<PowerNotice> {
        let pending = {
            let mut settling = self.schedule.lock().await;
            match settling.schedule.due(reading.reporting, now) {
                Some(due) if !settling.in_flight => {
                    let kind = match due {
                        Due::Booted => ReportKind::Booted,
                        Due::Heartbeat => ReportKind::Heartbeat,
                    };
                    let failed_before = settling.schedule.failed_attempts();
                    let sequence = settling.schedule.next_sequence();
                    let sent = report(
                        kind,
                        reading,
                        &self.run,
                        sequence,
                        failed_before,
                        settling.schedule.previous(),
                        None,
                    );
                    settling.in_flight = true;
                    Some((due, kind, failed_before, sent))
                }
                _ => None,
            }
        };
        let outcome = match &pending {
            Some((.., sent)) => Some(self.reporter.report(sent).await),
            None => None,
        };
        let mut settling = self.schedule.lock().await;
        if let (Some((due, kind, failed_before, _)), Some(outcome)) = (pending, outcome) {
            settling.in_flight = false;
            match outcome {
                Ok(answer) => {
                    settling.schedule.delivered(due, now);
                    if failed_before > 0 || due == Due::Booted {
                        tracing::info!(
                            target: "giap::trace",
                            kind = "pond_status_delivered",
                            report = ?kind,
                            failed_attempts = failed_before,
                            coordinator_state = %answer.state,
                            outage_cause = answer.last_outage.as_ref().map(|o| o.cause.as_str()).unwrap_or(""),
                            "the coordinator has the Pond's status"
                        );
                    }
                    if let Some(cut) = settling.cuts.newly_ended(&answer) {
                        settling.untold_cut = Some(cut);
                    }
                    if due == Due::Booted {
                        settling.booted_answer = Some(answer);
                    }
                }
                Err(error) => {
                    settling.schedule.failed(now);
                    // Once per streak: the next attempts fail the same way until the home's
                    // connection or the coordinator comes back.
                    if failed_before == 0 {
                        tracing::warn!(
                            target: "giap::trace",
                            kind = "pond_status_undelivered",
                            report = ?kind,
                            error = %format!("{error:#}"),
                            "the Pond's status did not reach the coordinator; retrying"
                        );
                    }
                }
            }
        }
        let Settling {
            schedule,
            booted_answer,
            undated_cut,
            ..
        } = &mut *settling;
        let notice = schedule.power_notice(reading.reporting, booted_answer.as_ref(), now);
        if matches!(notice, Some(PowerNotice::Announce { timed: None })) {
            *undated_cut = Some(UndatedCut::default());
        }
        notice
    }

    /// The power cut [`tick`](Self::tick) announced without times, once its end can be told: by the
    /// coordinator if it answers after all, else by the host's own clock once that is synchronised.
    /// `None` until then, and once handed over. `serve` asks after every tick, with its reading.
    pub async fn take_dated_power_cut(
        &self,
        reading: &HostReading,
        now: Instant,
    ) -> Option<PastOutage> {
        let mut settling = self.schedule.lock().await;
        let Settling {
            booted_answer,
            undated_cut,
            ..
        } = &mut *settling;
        // Asked too late to stop the notice, but not to keep a planned stop out of the report.
        if booted_answer
            .as_ref()
            .is_some_and(CoordinatorView::was_planned)
        {
            *undated_cut = None;
        }
        let undated = undated_cut.as_mut()?;
        let (ended_at, lasted) = match booted_answer.as_ref().and_then(CoordinatorView::power_cut) {
            Some(cut) => (cut.ended_at, Some(cut.lasted)),
            None => {
                let came_up_at = reading.came_up_at()?;
                let right_since = *undated.clock_right_since.get_or_insert(now);
                if reading.reporting
                    && booted_answer.is_none()
                    && now.duration_since(right_since) < COORDINATOR_GRACE
                {
                    return None;
                }
                (came_up_at, None)
            }
        };
        *undated_cut = None;
        Some(PastOutage {
            kind: OutageKind::Power,
            ended_at,
            lasted_secs: lasted.map(|lasted| lasted.as_secs()),
        })
    }

    /// The internet cut the coordinator last reported, once per cut: a network loss of at least two
    /// minutes that ended during this run. `serve` asks after every [`tick`](Self::tick).
    pub async fn take_internet_cut(&self) -> Option<CutTimes> {
        self.schedule.lock().await.untold_cut.take()
    }

    /// Tells the coordinator the Pond is stopping on purpose, and stops every later report.
    /// Returns whether the coordinator has it; the caller bounds how long it waits.
    pub async fn going_down(&self, reason: StopReason, reading: &HostReading) -> bool {
        let mut settling = self.schedule.lock().await;
        settling.schedule.stop();
        if !reading.reporting {
            return false;
        }
        let sequence = settling.schedule.next_sequence();
        let sent = report(
            ReportKind::GoingDown,
            reading,
            &self.run,
            sequence,
            settling.schedule.failed_attempts(),
            settling.schedule.previous(),
            Some(reason),
        );
        match self.reporter.report(&sent).await {
            Ok(_) => {
                tracing::info!(
                    target: "giap::trace",
                    kind = "pond_status_going_down",
                    reason = reason.as_str(),
                    "the coordinator knows the Pond is stopping"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    target: "giap::trace",
                    kind = "pond_status_going_down_undelivered",
                    reason = reason.as_str(),
                    error = %format!("{error:#}"),
                    "the coordinator was not told the Pond is stopping; phones will see it go silent"
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::domain::pond_status::{
        Outage, PreviousShutdown, HEARTBEAT_INTERVAL, NOTICE_WAIT,
    };
    use crate::network::mocks::mock_pond_status_reporter::MockPondStatusReporter;

    const BOOT_A: &str = "0b5e1c2a-1111-4222-8333-944455556666";
    const BOOT_B: &str = "7f00aa10-2222-4333-8444-a55566667777";

    fn reading(reporting: bool) -> HostReading {
        HostReading {
            reporting,
            boot_id: Some(BOOT_B.into()),
            uptime_seconds: Some(600),
            process_seconds: 60,
            clock_synchronized: Some(true),
            clock: "2026-12-24T07:20:00Z".parse().unwrap(),
            node_state: "Running".into(),
        }
    }

    /// The same host while its clock is still where the power cut left it.
    fn unset_clock(reporting: bool) -> HostReading {
        HostReading {
            clock_synchronized: Some(false),
            clock: "2026-12-24T02:01:00Z".parse().unwrap(),
            ..reading(reporting)
        }
    }

    /// When [`reading`]'s host came up: ten minutes of uptime before its clock.
    const CAME_UP: &str = "2026-12-24T07:10:00Z";

    fn cut(ended_at: i64, secs: u64) -> CutTimes {
        CutTimes {
            ended_at: chrono::DateTime::from_timestamp(ended_at, 0).unwrap(),
            lasted: Duration::from_secs(secs),
        }
    }

    fn power_loss(started_at: i64, ended_at: i64) -> CoordinatorView {
        CoordinatorView {
            state: "back".into(),
            last_outage: Some(Outage {
                cause: "power_loss".into(),
                started_at,
                ended_at,
            }),
        }
    }

    fn reports(
        previous: PreviousRun,
        start: Instant,
    ) -> (Arc<MockPondStatusReporter>, PondStatusReports) {
        let reporter = Arc::new(MockPondStatusReporter::new());
        let reports = PondStatusReports::new(
            reporter.clone(),
            "run-0123456789abcdef".into(),
            previous,
            start,
        );
        (reporter, reports)
    }

    #[tokio::test]
    async fn after_a_power_cut_the_notice_waits_for_the_coordinators_duration() {
        let start = Instant::now();
        let (reporter, reports) =
            reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        reporter.set_failing(true);
        assert_eq!(
            reports.tick(&reading(true), start).await,
            None,
            "home internet still down"
        );
        assert!(reporter.sent().is_empty());

        reporter.set_failing(false);
        reporter.set_answer(power_loss(10_000, 10_000 + 85 * 60));
        let notice = reports.tick(&reading(true), start + TICK).await;
        assert_eq!(
            notice,
            Some(PowerNotice::Announce {
                timed: Some(cut(10_000 + 85 * 60, 85 * 60))
            })
        );
        assert_eq!(
            reports
                .take_dated_power_cut(&reading(true), start + TICK)
                .await,
            None,
            "the notice carried its times"
        );
        let sent = reporter.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].kind, ReportKind::Booted);
        assert_eq!(sent[0].previous_shutdown, Some(PreviousShutdown::Unclean));
        assert_eq!(sent[0].network.failed_attempts, 1);
        assert_eq!(sent[0].sequence, 2, "the failed attempt spent sequence 1");

        // Heartbeats follow on the interval, and the notice is not repeated.
        assert_eq!(
            reports
                .tick(&reading(true), start + TICK + HEARTBEAT_INTERVAL)
                .await,
            None
        );
        let sent = reporter.sent();
        assert_eq!(sent.last().unwrap().kind, ReportKind::Heartbeat);
        assert_eq!(sent.last().unwrap().previous_shutdown, None);
    }

    #[tokio::test]
    async fn an_internet_cut_the_coordinator_timed_is_handed_over_once() {
        let start = Instant::now();
        let (reporter, reports) = reports(PreviousRun::from_marker(None, Some(BOOT_B)), start);
        reporter.set_answer(CoordinatorView {
            state: "back".into(),
            last_outage: Some(Outage {
                cause: "planned".into(),
                started_at: 1_000,
                ended_at: 1_030,
            }),
        });
        reports.tick(&reading(true), start).await;
        assert_eq!(
            reports.take_internet_cut().await,
            None,
            "the restart was planned"
        );

        reporter.set_answer(CoordinatorView {
            state: "online".into(),
            last_outage: Some(Outage {
                cause: "network_loss".into(),
                started_at: 5_000,
                ended_at: 5_000 + 9 * 60,
            }),
        });
        reports
            .tick(&reading(true), start + HEARTBEAT_INTERVAL)
            .await;
        assert_eq!(
            reports.take_internet_cut().await,
            Some(cut(5_000 + 9 * 60, 9 * 60))
        );
        assert_eq!(reports.take_internet_cut().await, None, "handed over once");
        reports
            .tick(&reading(true), start + 2 * HEARTBEAT_INTERVAL)
            .await;
        assert_eq!(
            reports.take_internet_cut().await,
            None,
            "the same cut again is not news"
        );
    }

    #[tokio::test]
    async fn with_remote_access_off_nothing_is_sent_and_the_notice_goes_at_once() {
        let start = Instant::now();
        let (reporter, reports) =
            reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        assert_eq!(
            reports.tick(&reading(false), start).await,
            Some(PowerNotice::Announce { timed: None })
        );
        assert!(reporter.sent().is_empty());
    }

    #[tokio::test]
    async fn with_no_coordinator_a_power_cut_is_dated_only_once_the_clock_is_right() {
        let start = Instant::now();
        let (_, reports) = reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        let unset = unset_clock(false);
        assert_eq!(
            reports.tick(&unset, start).await,
            Some(PowerNotice::Announce { timed: None }),
            "the household is told at once"
        );
        assert_eq!(
            reports.take_dated_power_cut(&unset, start).await,
            None,
            "a clock five hours behind says nothing"
        );

        let later = start + TICK;
        assert_eq!(reports.tick(&reading(false), later).await, None);
        assert_eq!(
            reports.take_dated_power_cut(&reading(false), later).await,
            Some(PastOutage {
                kind: OutageKind::Power,
                ended_at: CAME_UP.parse().unwrap(),
                lasted_secs: None,
            })
        );
        assert_eq!(
            reports.take_dated_power_cut(&reading(false), later).await,
            None,
            "once"
        );
    }

    /// The router came back without its internet for longer than the notice waits.
    #[tokio::test]
    async fn a_coordinator_that_answers_after_the_notice_still_times_the_cut() {
        let start = Instant::now();
        let (reporter, reports) =
            reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        reporter.set_failing(true);
        let waited = start + NOTICE_WAIT;
        assert_eq!(
            reports.tick(&unset_clock(true), waited).await,
            Some(PowerNotice::Announce { timed: None })
        );
        assert_eq!(
            reports
                .take_dated_power_cut(&unset_clock(true), waited)
                .await,
            None
        );
        assert_eq!(
            reports.take_dated_power_cut(&reading(true), waited).await,
            None,
            "the clock is right, and the coordinator may be about to answer"
        );

        reporter.set_failing(false);
        reporter.set_answer(power_loss(10_000, 10_000 + 85 * 60));
        let answered = waited + RETRY_CEILING;
        assert_eq!(reports.tick(&reading(true), answered).await, None);
        assert_eq!(
            reports.take_dated_power_cut(&reading(true), answered).await,
            Some(PastOutage {
                kind: OutageKind::Power,
                ended_at: cut(10_000 + 85 * 60, 0).ended_at,
                lasted_secs: Some(85 * 60),
            })
        );
    }

    #[tokio::test]
    async fn a_stop_the_coordinator_calls_planned_after_the_notice_is_not_reported_as_a_cut() {
        let start = Instant::now();
        let (reporter, reports) =
            reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        reporter.set_failing(true);
        let waited = start + NOTICE_WAIT;
        assert!(reports.tick(&reading(true), waited).await.is_some());

        reporter.set_failing(false);
        let mut planned = power_loss(10_000, 10_600);
        planned.last_outage.as_mut().unwrap().cause = "planned".into();
        reporter.set_answer(planned);
        let answered = waited + RETRY_CEILING;
        assert_eq!(reports.tick(&reading(true), answered).await, None);
        for at in [answered, answered + COORDINATOR_GRACE] {
            assert_eq!(reports.take_dated_power_cut(&reading(true), at).await, None);
        }
    }

    #[tokio::test]
    async fn a_coordinator_that_never_answers_does_not_keep_the_cut_from_the_report() {
        let start = Instant::now();
        let (reporter, reports) =
            reports(PreviousRun::from_marker(Some(BOOT_A), Some(BOOT_B)), start);
        reporter.set_failing(true);
        let waited = start + NOTICE_WAIT;
        assert!(reports.tick(&reading(true), waited).await.is_some());
        assert_eq!(
            reports.take_dated_power_cut(&reading(true), waited).await,
            None
        );
        let dated = reports
            .take_dated_power_cut(&reading(true), waited + COORDINATOR_GRACE)
            .await
            .expect("dated by the host's own clock");
        assert_eq!(
            dated.ended_at,
            CAME_UP.parse::<chrono::DateTime<chrono::Utc>>().unwrap()
        );
        assert_eq!(dated.lasted_secs, None);
    }

    #[tokio::test]
    async fn going_down_names_its_reason_and_ends_the_heartbeats() {
        let start = Instant::now();
        let (reporter, reports) = reports(PreviousRun::from_marker(None, Some(BOOT_B)), start);
        assert_eq!(reports.tick(&reading(true), start).await, None);
        assert!(reports.going_down(StopReason::Update, &reading(true)).await);
        assert_eq!(
            reports
                .tick(&reading(true), start + 3 * HEARTBEAT_INTERVAL)
                .await,
            None
        );
        let sent = reporter.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].kind, ReportKind::GoingDown);
        assert_eq!(sent[1].reason, Some(StopReason::Update));

        reporter.set_failing(true);
        assert!(
            !reports
                .going_down(StopReason::Shutdown, &reading(true))
                .await
        );
        assert!(
            !reports
                .going_down(StopReason::Shutdown, &reading(false))
                .await
        );
    }

    /// A coordinator that holds every report but `going_down` until released.
    struct Stalling(tokio::sync::Notify);

    #[async_trait::async_trait]
    impl PondStatusReporter for Stalling {
        async fn report(
            &self,
            report: &crate::network::domain::pond_status::StatusReport,
        ) -> anyhow::Result<CoordinatorView> {
            if report.kind != ReportKind::GoingDown {
                self.0.notified().await;
            }
            Ok(CoordinatorView {
                state: "online".into(),
                last_outage: None,
            })
        }
    }

    #[tokio::test]
    async fn going_down_is_not_kept_waiting_by_a_report_in_flight() {
        let start = Instant::now();
        let stalling = Arc::new(Stalling(tokio::sync::Notify::new()));
        let reports = Arc::new(PondStatusReports::new(
            stalling.clone(),
            "run-0123456789abcdef".into(),
            PreviousRun::from_marker(None, Some(BOOT_B)),
            start,
        ));
        let ticking = tokio::spawn({
            let reports = reports.clone();
            async move { reports.tick(&reading(true), start).await }
        });
        tokio::task::yield_now().await;
        let told = tokio::time::timeout(
            Duration::from_secs(5),
            reports.going_down(StopReason::Restart, &reading(true)),
        )
        .await
        .expect("going_down waited on the heartbeat");
        assert!(told);
        stalling.0.notify_one();
        ticking.await.unwrap();
    }
}
