//! What became of a queued notice: whether its phone was woken, fetched it, showed it and had it
//! opened. "Queued" says only that a row exists; these say whether anybody got it.

use chrono::{DateTime, Duration, Utc};
use pond_voice::text::{is_hr, strip_inline_md, strip_line_prefix};
use serde::Serialize;

use crate::mcp::ports::notification::{per_device_notification_id, Notification, OpenScreen};
use crate::shared::services::agent_activations::local_clock_label;
use crate::shared::services::passages::clip;

/// The `data` key a producer sets on a notice that should be said aloud in the room when no phone
/// fetches it, such as a reminder that has come due.
pub const SPEAK_IF_UNFETCHED_KEY: &str = "speak_if_unfetched";

/// The `data` key a producer sets on a notice that must not wait for quiet hours to end: a
/// reminder set for that time, or an answer to something the person just asked for.
pub const QUIET_PASS_KEY: &str = "quiet_pass";

/// The `data` key a producer sets on a notice that leads the quiet-hours summary instead of being
/// one line in it: why the Pond was out of reach overnight is the morning's news, and a list of
/// titles would drop how long it lasted.
pub const LEADS_MORNING_KEY: &str = "leads_morning";

/// The `data` key that says whom a phone's copy was for, with [`HOUSEHOLD_AUDIENCE`] on every copy
/// of a household notice and nothing on one addressed to a member or a device. A copy names one
/// phone as its target either way, so without it a phone that becomes a guest's could not tell
/// which of the notices it holds to hide. The sender sets it; producers never do.
pub const AUDIENCE_KEY: &str = "audience";
pub const HOUSEHOLD_AUDIENCE: &str = "household";

/// Whether a notice goes out in quiet hours: an alert, or one its producer marked.
pub fn passes_quiet_hours(notification: &Notification) -> bool {
    notification.category == "alert" || flag(notification, QUIET_PASS_KEY)
}

fn flag(notification: &Notification, key: &str) -> bool {
    notification
        .data
        .as_ref()
        .and_then(|d| d.get(key))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// `data` with `key` set, for a producer marking a notice.
pub fn marked(data: Option<serde_json::Value>, key: &str) -> Option<serde_json::Value> {
    with_field(data, key, serde_json::Value::Bool(true))
}

/// `data` marked as a household notice's ([`AUDIENCE_KEY`]).
pub fn for_household(data: Option<serde_json::Value>) -> Option<serde_json::Value> {
    with_field(data, AUDIENCE_KEY, HOUSEHOLD_AUDIENCE.into())
}

/// A payload that is not an object is replaced: there is nowhere in it to put a key.
fn with_field(
    data: Option<serde_json::Value>,
    key: &str,
    value: serde_json::Value,
) -> Option<serde_json::Value> {
    let mut fields = match data {
        Some(serde_json::Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    fields.insert(key.to_string(), value);
    Some(serde_json::Value::Object(fields))
}

/// How much of a held notice's text the summary quotes.
const QUOTED_BYTES: usize = 160;

/// A notice quiet hours held back for one phone.
#[derive(Debug, Clone)]
pub struct HeldNotice {
    pub notification: Notification,
    /// Whether it is this phone's copy of a household notice, rather than addressed to it or its
    /// member.
    pub household: bool,
}

/// How the id begins of a summary holding only what was addressed to its phone or that phone's
/// member. The history keeps the notices themselves and no summary, so this is what says that a
/// guest's phone may be shown it.
pub const OWN_SUMMARY_PREFIX: &str = "quiet-own-";

/// The one notice a phone gets for the several held in quiet hours, saying what happened. One
/// marked [`LEADS_MORNING_KEY`] gives the summary its title, body and tap, and the rest are listed
/// under it; without one a tap opens the list of notices. Times are on IANA `timezone`.
///
/// It repeats what was held, so its id and its [`AUDIENCE_KEY`] say whether any of that was the
/// household's: such an id ends in `:{device_id}`, as a household copy's does (`is_household_copy`),
/// and the summary is hidden from a phone that becomes a guest's. Any other begins with
/// [`OWN_SUMMARY_PREFIX`].
pub fn morning_notice(
    device_id: &str,
    held: &[HeldNotice],
    at: DateTime<Utc>,
    timezone: &str,
) -> Notification {
    let stamp = at.format("%Y%m%d%H%M");
    let household = held.iter().any(|h| h.household);
    let id = match household {
        true => per_device_notification_id(&format!("quiet-{stamp}"), device_id),
        false => format!("{OWN_SUMMARY_PREFIX}{stamp}-{device_id}"),
    };
    let held: Vec<&Notification> = held.iter().map(|h| &h.notification).collect();
    let lead = held
        .iter()
        .copied()
        .rev()
        .find(|n| flag(n, LEADS_MORNING_KEY));
    let rest: Vec<&Notification> = held
        .iter()
        .copied()
        .filter(|n| lead.is_none_or(|lead| !std::ptr::eq(*n, lead)))
        .collect();
    let said = said_lines(&rest, at, timezone).join("\n");
    let (title, body, data) = match lead {
        Some(lead) => (
            lead.title.clone(),
            format!("{}\nAlso from quiet hours:\n{said}", lead.body),
            lead.data.clone(),
        ),
        None => (
            format!("{} notices from quiet hours", held.len()),
            said,
            Some(OpenScreen::Notifications.data()),
        ),
    };
    Notification {
        id,
        target: device_id.to_string(),
        category: "info".to_string(),
        title,
        body,
        timestamp: at.to_rfc3339(),
        data: match household {
            true => for_household(data),
            false => data,
        },
    }
}

/// Whether `later` tells of the same thing again. One waiting for an answer is a thing of its own
/// unless it says the same: two suggestions, or two reminders, share a title and nothing else.
fn repeats(earlier: &Notification, later: &Notification) -> bool {
    earlier.title == later.title
        && earlier.category == later.category
        && (later.category != "action_required" || earlier.body == later.body)
}

/// A line for each thing that happened, in the order it first did. Repeats are one line with a
/// count, the last one's time and its text, so an alert that went off all night does not push
/// everything else out.
fn said_lines(notices: &[&Notification], now: DateTime<Utc>, timezone: &str) -> Vec<String> {
    const NAMED: usize = 6;
    let mut groups: Vec<(usize, &Notification)> = Vec::new();
    for &notice in notices {
        match groups.iter_mut().find(|(_, n)| repeats(n, notice)) {
            Some(group) => *group = (group.0 + 1, notice),
            None => groups.push((1, notice)),
        }
    }
    let mut lines: Vec<String> = groups
        .iter()
        .take(NAMED)
        .map(|(times, last)| {
            let mut line = last.title.clone();
            if *times > 1 {
                line.push_str(&format!(", {times} times"));
                if let Ok(when) = DateTime::parse_from_rfc3339(&last.timestamp) {
                    let clock = local_clock_label(when.with_timezone(&Utc), now, timezone);
                    line.push_str(&format!(", last at {clock}"));
                }
            }
            let text = one_line(&last.body);
            if !text.is_empty() {
                line.push_str(&format!(": {}", clip(&text, QUOTED_BYTES)));
            }
            line
        })
        .collect();
    let unnamed: usize = groups.iter().skip(NAMED).map(|(times, _)| times).sum();
    if unnamed > 0 {
        lines.push(format!("and {unnamed} more"));
    }
    lines
}

/// A body's words on one line without their Markdown. Its line marks go before the lines are
/// joined: a phone knows a heading or a bullet only at the start of a line.
fn one_line(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines().map(str::trim).filter(|line| !is_hr(line)) {
        let words = strip_inline_md(strip_line_prefix(line));
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        if words.is_empty() {
            continue;
        }
        if !out.is_empty() {
            let paused = out.ends_with(['.', ',', ':', ';', '!', '?']);
            out.push_str(if paused { " " } else { ", " });
        }
        out.push_str(&words);
    }
    out
}

/// How asking a phone's push service to wake it went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Sent,
    NotSent(WakeGap),
}

/// Why no wake left the pond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeGap {
    /// The phone never registered a push token.
    NoToken,
    /// This pond has no key for the phone's push service.
    NoKey,
    /// The token is of a kind the pond does not send to.
    NoSender,
}

impl WakeGap {
    pub fn as_str(self) -> &'static str {
        match self {
            WakeGap::NoToken => "no_token",
            WakeGap::NoKey => "no_key",
            WakeGap::NoSender => "no_sender",
        }
    }
}

/// A copy queued for a phone that the phone has not fetched.
#[derive(Debug, Clone)]
pub struct UnfetchedNotice {
    pub notification: Notification,
    pub queued_at: DateTime<Utc>,
    pub wakes: u32,
    pub last_wake_at: Option<DateTime<Utc>>,
    pub spoken: bool,
}

impl UnfetchedNotice {
    pub fn wants_speaking(&self) -> bool {
        flag(&self.notification, SPEAK_IF_UNFETCHED_KEY)
    }
}

/// When an unfetched copy is woken again, and when it is given up on.
#[derive(Debug, Clone, Copy)]
pub struct RewakePolicy {
    /// How long a copy sits unfetched before the first repeat.
    pub first_after: Duration,
    /// The longest gap between repeats; each gap doubles up to this.
    pub longest_gap: Duration,
    /// Wakes in all, the first included.
    pub most_wakes: u32,
    /// A copy older than this is left for the phone to find when it next opens.
    pub gives_up_after: Duration,
    /// How long a copy that asks to be spoken sits unfetched before it is said in the room.
    pub speaks_after: Duration,
    /// A copy older than this is no longer worth saying: the moment has passed.
    pub speaks_until: Duration,
}

impl Default for RewakePolicy {
    fn default() -> Self {
        Self {
            first_after: Duration::minutes(2),
            longest_gap: Duration::minutes(60),
            most_wakes: 6,
            gives_up_after: Duration::hours(24),
            speaks_after: Duration::minutes(5),
            speaks_until: Duration::minutes(30),
        }
    }
}

impl RewakePolicy {
    /// The gap that must pass after wake number `wakes` before the next one.
    fn gap_after(&self, wakes: u32) -> Duration {
        let doubled = self
            .first_after
            .checked_mul(1 << wakes.saturating_sub(1).min(16))
            .unwrap_or(self.longest_gap);
        doubled.min(self.longest_gap)
    }

    pub fn wake_is_due(&self, notice: &UnfetchedNotice, now: DateTime<Utc>) -> bool {
        if notice.wakes >= self.most_wakes || now - notice.queued_at > self.gives_up_after {
            return false;
        }
        let since = notice.last_wake_at.unwrap_or(notice.queued_at);
        now - since >= self.gap_after(notice.wakes.max(1))
    }

    pub fn speaking_is_due(&self, notice: &UnfetchedNotice, now: DateTime<Utc>) -> bool {
        notice.wants_speaking()
            && !notice.spoken
            && now - notice.queued_at >= self.speaks_after
            && now - notice.queued_at <= self.speaks_until
    }
}

/// The record's totals over a period, for the reliability report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DeliveryTotals {
    /// Copies queued for phones.
    pub queued: u64,
    /// Copies a push wake was sent for.
    pub woken: u64,
    /// Copies their phone fetched.
    pub fetched: u64,
    /// Copies fetched within a minute of being queued.
    pub fetched_within_a_minute: u64,
    /// Copies fetched more than an hour after being queued.
    pub fetched_after_an_hour: u64,
    /// Copies the phone said it showed.
    pub shown: u64,
    /// Copies the person opened.
    pub opened: u64,
    /// Copies said aloud in the room because no phone fetched them.
    pub spoken: u64,
}

impl DeliveryTotals {
    pub fn never_fetched(&self) -> u64 {
        self.queued.saturating_sub(self.fetched)
    }

    /// Whole percent of queued copies fetched within a minute; `None` when nothing was queued.
    pub fn percent_within_a_minute(&self) -> Option<u64> {
        (self.queued > 0).then(|| self.fetched_within_a_minute * 100 / self.queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn notice(
        queued_mins_ago: i64,
        wakes: u32,
        last_wake_mins_ago: Option<i64>,
    ) -> UnfetchedNotice {
        let now = now();
        UnfetchedNotice {
            notification: Notification {
                id: "n1:phone".into(),
                target: "phone".into(),
                category: "info".into(),
                title: "Reminder: get superglue".into(),
                body: String::new(),
                timestamp: now.to_rfc3339(),
                data: Some(json!({ SPEAK_IF_UNFETCHED_KEY: true })),
            },
            queued_at: now - Duration::minutes(queued_mins_ago),
            wakes,
            last_wake_at: last_wake_mins_ago.map(|m| now - Duration::minutes(m)),
            spoken: false,
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-13T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn repeats_wait_longer_each_time_and_stop() {
        let policy = RewakePolicy::default();
        assert!(
            !policy.wake_is_due(&notice(1, 1, Some(1)), now()),
            "too soon"
        );
        assert!(policy.wake_is_due(&notice(2, 1, Some(2)), now()));
        assert!(
            !policy.wake_is_due(&notice(5, 2, Some(3)), now()),
            "second gap is four minutes"
        );
        assert!(policy.wake_is_due(&notice(6, 2, Some(4)), now()));
        assert!(
            !policy.wake_is_due(&notice(600, 6, Some(120)), now()),
            "six wakes is the most"
        );
        assert!(
            !policy.wake_is_due(&notice(25 * 60, 2, Some(600)), now()),
            "a day old is left"
        );
    }

    #[test]
    fn a_copy_never_woken_is_woken_once_it_has_waited() {
        let policy = RewakePolicy::default();
        assert!(!policy.wake_is_due(&notice(1, 0, None), now()));
        assert!(policy.wake_is_due(&notice(3, 0, None), now()));
    }

    #[test]
    fn only_a_notice_that_asks_is_spoken_and_only_once() {
        let policy = RewakePolicy::default();
        assert!(
            !policy.speaking_is_due(&notice(4, 1, Some(4)), now()),
            "not five minutes yet"
        );
        assert!(policy.speaking_is_due(&notice(5, 1, Some(5)), now()));

        assert!(
            !policy.speaking_is_due(&notice(31, 1, Some(9)), now()),
            "the moment has passed"
        );

        let mut said = notice(9, 1, Some(9));
        said.spoken = true;
        assert!(!policy.speaking_is_due(&said, now()));

        let mut quiet = notice(9, 1, Some(9));
        quiet.notification.data = Some(json!({"open": "devices"}));
        assert!(!policy.speaking_is_due(&quiet, now()));
    }

    #[test]
    fn only_alerts_and_marked_notices_pass_quiet_hours() {
        let mut n = notice(0, 0, None).notification;
        n.data = None;
        assert!(!passes_quiet_hours(&n), "a plain notice waits");
        n.data = marked(Some(json!({"open": "todos"})), QUIET_PASS_KEY);
        assert!(passes_quiet_hours(&n));
        assert_eq!(
            n.data.as_ref().unwrap()["open"],
            "todos",
            "marking keeps the rest"
        );
        n.data = None;
        n.category = "alert".into();
        assert!(passes_quiet_hours(&n));
    }

    fn held(title: &str, body: &str, timestamp: &str) -> Notification {
        let mut n = notice(0, 0, None).notification;
        n.title = title.into();
        n.body = body.into();
        n.timestamp = timestamp.into();
        n
    }

    fn household(notification: Notification) -> HeldNotice {
        HeldNotice {
            notification,
            household: true,
        }
    }

    /// A phone that becomes a guest's must not keep a summary that repeats household notices.
    #[test]
    fn the_morning_notice_says_whether_it_repeats_the_households_words() {
        use crate::mcp::domain::notification_history::is_household_copy;
        let theirs = HeldNotice {
            household: false,
            ..household(notice(0, 0, None).notification)
        };
        let own = morning_notice("phone", std::slice::from_ref(&theirs), now(), "UTC");
        assert!(!is_household_copy(&own.id, "phone"), "{}", own.id);
        assert!(own.id.starts_with(OWN_SUMMARY_PREFIX), "{}", own.id);
        assert!(own.data.unwrap().get(AUDIENCE_KEY).is_none());

        // One household notice among them is enough to mark the whole summary.
        let mixed = [household(notice(0, 0, None).notification), theirs];
        let both = morning_notice("phone", &mixed, now(), "UTC");
        assert!(is_household_copy(&both.id, "phone"), "{}", both.id);
        assert_eq!(both.data.unwrap()[AUDIENCE_KEY], HOUSEHOLD_AUDIENCE);
    }

    #[test]
    fn the_morning_notice_names_what_was_held() {
        let held: Vec<HeldNotice> = (1..=8)
            .map(|i| {
                let mut n = held(&format!("Notice {i}"), &format!("Thing {i}\nhappened."), "");
                n.data = Some(json!({"open": "chat", "session_id": format!("s{i}")}));
                household(n)
            })
            .collect();
        let morning = morning_notice("phone", &held, now(), "UTC");
        assert_eq!(morning.title, "8 notices from quiet hours");
        assert_eq!(morning.body.lines().count(), 7);
        assert!(morning.body.starts_with("Notice 1: Thing 1, happened.\n"));
        assert!(morning.body.ends_with("and 2 more"));
        assert_eq!(morning.target, "phone");
        assert_eq!(
            morning.data.unwrap(),
            json!({"open": "notifications", AUDIENCE_KEY: HOUSEHOLD_AUDIENCE})
        );
    }

    #[test]
    fn two_things_waiting_for_an_answer_are_two_lines_though_they_share_a_title() {
        let asked = |body: &str| Notification {
            category: "action_required".into(),
            ..held("Reminder", body, "2026-11-13T05:00:00+00:00")
        };
        let all = [
            asked("Take your tablets"),
            asked("Call the garage"),
            asked("Call the garage"),
        ]
        .map(household);
        assert_eq!(
            morning_notice("phone", &all, now(), "UTC").body,
            "Reminder: Take your tablets\nReminder, 2 times, last at 05:00: Call the garage"
        );
    }

    #[test]
    fn markdown_is_taken_out_before_the_lines_are_joined() {
        assert_eq!(
            one_line("## Top news\n\n- **Rain** in Nairobi\n- Fuel prices up.\n---\nMore [here](https://x.y)"),
            "Top news, Rain in Nairobi, Fuel prices up. More here"
        );
    }

    #[test]
    fn an_alert_that_went_off_all_night_is_one_line_with_its_last_time() {
        let night: DateTime<Utc> = "2026-12-24T05:00:00Z".parse().unwrap();
        let mut all: Vec<Notification> = (1..=8)
            .map(|i| {
                held(
                    "Late night gate alert",
                    &format!("Camera c920 saw someone, visit {i}."),
                    &format!("2026-12-24T00:0{i}:00+00:00"),
                )
            })
            .collect();
        all.insert(
            3,
            held("Your news is ready", "", "2026-12-24T00:30:00+00:00"),
        );
        let morning = morning_notice(
            "phone",
            &all.into_iter().map(household).collect::<Vec<_>>(),
            night,
            "Africa/Nairobi",
        );
        assert_eq!(morning.title, "9 notices from quiet hours");
        assert_eq!(
            morning.body,
            "Late night gate alert, 8 times, last at 03:08: Camera c920 saw someone, visit 8.\n\
             Your news is ready"
        );
    }

    #[test]
    fn a_long_text_is_cut_in_the_summary() {
        let all = [
            held("Morning brief", &"rain ".repeat(100), ""),
            held("Other", "", ""),
        ]
        .map(household);
        let morning = morning_notice("phone", &all, now(), "UTC");
        let first = morning.body.lines().next().unwrap();
        assert!(first.len() <= "Morning brief: ".len() + QUOTED_BYTES);
    }

    #[test]
    fn an_outage_held_overnight_leads_the_morning_notice() {
        let titled = |title: &str, data: serde_json::Value| {
            let mut n = notice(0, 0, None).notification;
            n.title = title.into();
            n.body = format!("{title}, in full.");
            n.data = Some(data);
            household(n)
        };
        let held = vec![
            titled("Daily Brief check", json!({"open": "schedule"})),
            titled(
                "Your Pond lost power",
                json!({"kind": "pond_lost_power", LEADS_MORNING_KEY: true}),
            ),
            titled("Your news is ready", json!({"open": "news"})),
        ];
        let morning = morning_notice("phone", &held, now(), "UTC");
        assert_eq!(morning.title, "Your Pond lost power");
        assert_eq!(
            morning.body,
            "Your Pond lost power, in full.\nAlso from quiet hours:\nDaily Brief check: \
             Daily Brief check, in full.\nYour news is ready: Your news is ready, in full."
        );
        assert_eq!(
            morning.data.unwrap()["kind"],
            "pond_lost_power",
            "a tap opens the outage"
        );
    }

    #[test]
    fn totals_say_what_share_arrived_in_a_minute() {
        let totals = DeliveryTotals {
            queued: 20,
            fetched: 15,
            fetched_within_a_minute: 9,
            ..DeliveryTotals::default()
        };
        assert_eq!(totals.never_fetched(), 5);
        assert_eq!(totals.percent_within_a_minute(), Some(45));
        assert_eq!(DeliveryTotals::default().percent_within_a_minute(), None);
    }
}
