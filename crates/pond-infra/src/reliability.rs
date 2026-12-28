//! Reads the reliability report out of the pond's two databases. Only reads: it can run beside
//! a serving pond, over connections opened read-only.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use pond_core::mcp::ports::notification_queue::NotificationQueueRepository;
use pond_core::mcp::ports::notification_recipients::PHONE_CLIENT_TYPE;
use pond_core::shared::domain::reliability::{
    OutageKind, PastOutage, PhoneTotals, ReliabilityReport, TurnTotals, OUTAGE_END, OUTAGE_RECORD,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow};
use sqlx::{Pool, Row, Sqlite};

use crate::sqlite_notification_queue::SqliteNotificationQueue;

/// Where the pond looks for its push keys, under the data directory.
pub const ANDROID_PUSH_KEY: &str = "secrets/fcm-service-account.json";
pub const APPLE_PUSH_KEY: &str = "secrets/apns-key.json";

const SQLITE_STAMP: &str = "%Y-%m-%d %H:%M:%S";

/// A cut's two records, its event-log line and its notice, name the same end; those from before
/// they named one were written in the same breath. Two cuts of one kind never end this close: a power cut takes a boot, an internet one two minutes.
const SAME_CUT: Duration = Duration::seconds(60);

/// The report over the last `days` days, with phones counted as unseen past `unseen_days`.
pub async fn report(
    system: &Pool<Sqlite>,
    logs: &Pool<Sqlite>,
    data_dir: &Path,
    days: u32,
    unseen_days: u32,
    now: DateTime<Utc>,
) -> Result<ReliabilityReport> {
    let since = now - Duration::days(i64::from(days));
    let notices = Arc::new(SqliteNotificationQueue::new(system.clone()))
        .delivery_totals(since)
        .await
        .context("reading what became of notices")?;

    // A reply is any assistant message stored after the person's, in the same conversation. One the
    // person cut before it was answered did not go without a reply; one the pond's own stop dropped
    // did, and carries no such mark.
    let turns = sqlx::query(
        "SELECT COUNT(*) AS asked, \
                COALESCE(SUM(EXISTS (SELECT 1 FROM session_messages a \
                                     WHERE a.session_id = m.session_id AND a.role = 'assistant' \
                                       AND a.rowid > m.rowid)), 0) AS answered \
         FROM session_messages m JOIN sessions s ON s.id = m.session_id \
         WHERE m.role = 'user' AND m.created_at >= ? AND s.id NOT LIKE 'sched-%' \
           AND NOT CASE WHEN json_valid(m.note_json) \
                        THEN COALESCE(json_extract(m.note_json, '$.interrupted'), 0) \
                        ELSE 0 END \
           AND (s.surface_device_id IS NULL \
                OR s.surface_device_id NOT IN (SELECT id FROM devices WHERE is_test = 1))",
    )
    .bind(since.format(SQLITE_STAMP).to_string())
    .fetch_one(system)
    .await
    .context("counting messages and replies")?;

    let unseen_before = (now - Duration::days(i64::from(unseen_days))).to_rfc3339();
    let phones = sqlx::query(
        "SELECT COUNT(*) AS paired, \
                COALESCE(SUM(d.is_test), 0) AS test, \
                COALESCE(SUM(? > 0 AND COALESCE((SELECT MAX(t.last_seen_at) FROM session_tokens t \
                     WHERE t.device_id = d.id AND t.revoked_at IS NULL), '') NOT IN ('') \
                     AND (SELECT MAX(t.last_seen_at) FROM session_tokens t \
                          WHERE t.device_id = d.id AND t.revoked_at IS NULL) < ?), 0) AS unseen, \
                COALESCE(SUM(EXISTS (SELECT 1 FROM push_tokens p WHERE p.device_id = d.id)), 0) \
                    AS with_push_token \
         FROM devices d \
         WHERE d.device_type = ? \
           AND EXISTS (SELECT 1 FROM session_tokens t \
                       WHERE t.device_id = d.id AND t.revoked_at IS NULL)",
    )
    .bind(i64::from(unseen_days))
    .bind(unseen_before)
    .bind(PHONE_CLIENT_TYPE)
    .fetch_one(system)
    .await
    .context("counting phones")?;

    let stops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM event_log \
         WHERE timestamp >= ? AND json_extract(metadata, '$.kind') = 'shutdown'",
    )
    .bind(since.format(SQLITE_STAMP).to_string())
    .fetch_one(logs)
    .await
    .context("counting stops")?;

    let count = |row: &SqliteRow, name: &str| row.get::<i64, _>(name).max(0) as u64;
    Ok(ReliabilityReport {
        days,
        outages: outages(system, logs, since).await?,
        notices,
        turns: TurnTotals {
            asked: count(&turns, "asked"),
            answered: count(&turns, "answered"),
        },
        phones: PhoneTotals {
            paired: count(&phones, "paired"),
            test: count(&phones, "test"),
            unseen: count(&phones, "unseen"),
            with_push_token: count(&phones, "with_push_token"),
        },
        stops: stops.max(0) as u64,
        android_push_key: data_dir.join(ANDROID_PUSH_KEY).exists(),
        apple_push_key: data_dir.join(APPLE_PUSH_KEY).exists(),
    })
}

/// The power and internet cuts that ended since `since`, newest first. Each is in the event log, and
/// in the notice history too unless the household mutes system notices; one from before the event log
/// kept them is in the history alone, which does not say how long it lasted.
///
/// A cut ended when its row says ([`OUTAGE_END`]), not when the row was written. Only a row from
/// before rows said so is taken at its own time. A notice that says nobody knew is left out: the
/// event log has that cut once its end is known.
async fn outages(
    system: &Pool<Sqlite>,
    logs: &Pool<Sqlite>,
    since: DateTime<Utc>,
) -> Result<Vec<PastOutage>> {
    let since = since.format(SQLITE_STAMP).to_string();
    let recorded = sqlx::query(
        "SELECT COALESCE(datetime(json_extract(metadata, '$.' || ?), 'unixepoch'), timestamp) \
                    AS ended_at, \
                json_extract(metadata, '$.notice') AS notice, \
                json_extract(metadata, '$.lasted_secs') AS lasted_secs \
         FROM event_log \
         WHERE json_extract(metadata, '$.kind') = ? AND ended_at >= ?",
    )
    .bind(OUTAGE_END)
    .bind(OUTAGE_RECORD)
    .bind(&since)
    .fetch_all(logs)
    .await
    .context("reading the recorded cuts")?;
    let announced = sqlx::query(
        "SELECT COALESCE(datetime(json_extract(data, '$.' || ?1), 'unixepoch'), created_at) \
                    AS ended_at, \
                json_extract(data, '$.kind') AS notice, \
                json_extract(data, '$.lasted_secs') AS lasted_secs \
         FROM notification_history \
         WHERE audience = 'household' AND json_extract(data, '$.kind') IN (?2, ?3) \
           AND json_type(data, '$.' || ?1) IS NOT 'null' AND ended_at >= ?4",
    )
    .bind(OUTAGE_END)
    .bind(OutageKind::Power.notice_kind())
    .bind(OutageKind::Internet.notice_kind())
    .bind(&since)
    .fetch_all(system)
    .await
    .context("reading the announced cuts")?;

    let mut cuts: Vec<PastOutage> = recorded.iter().chain(&announced).filter_map(cut).collect();
    cuts.sort_by_key(|cut| std::cmp::Reverse(cut.ended_at));
    let mut kept: Vec<PastOutage> = Vec::new();
    for cut in cuts {
        let same = kept
            .iter_mut()
            .find(|k| k.kind == cut.kind && k.ended_at - cut.ended_at <= SAME_CUT);
        match same {
            Some(known) => known.lasted_secs = known.lasted_secs.or(cut.lasted_secs),
            None => kept.push(cut),
        }
    }
    Ok(kept)
}

/// A row of either record as a cut, or `None` for one that names no cut or no readable time.
fn cut(row: &SqliteRow) -> Option<PastOutage> {
    let notice: Option<String> = row.get("notice");
    let ended_at: String = row.get("ended_at");
    let lasted_secs: Option<i64> = row.get("lasted_secs");
    Some(PastOutage {
        kind: OutageKind::from_notice_kind(&notice?)?,
        ended_at: NaiveDateTime::parse_from_str(&ended_at, SQLITE_STAMP)
            .ok()?
            .and_utc(),
        lasted_secs: lasted_secs.and_then(|secs| u64::try_from(secs).ok()),
    })
}

/// One database of a pond that may be serving, opened so nothing can be written to it.
pub async fn open_read_only(path: &Path) -> Result<Pool<Sqlite>> {
    let options =
        SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))?.read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .with_context(|| format!("opening {} read-only", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[tokio::test]
    async fn the_report_counts_what_arrived_what_was_answered_and_who_is_around() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::init(tmp.path()).await.unwrap();
        let pool = db.system.clone();
        let now = Utc::now();
        for (id, is_test, seen_days_ago) in [("daily", 0, 1), ("drawer", 0, 20), ("harness", 1, 0)]
        {
            sqlx::query(
                "INSERT INTO devices (id, name, device_type, is_test) VALUES (?, ?, 'gotg', ?)",
            )
            .bind(id)
            .bind(id)
            .bind(is_test)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO session_tokens (token_hash, refresh_hash, device_id, client_id, \
                 client_type, created_at, expires_at, refresh_expires_at, last_seen_at) \
                 VALUES (?, ?, ?, ?, 'gotg', '', '', '', ?)",
            )
            .bind(format!("h-{id}"))
            .bind(format!("r-{id}"))
            .bind(id)
            .bind(id)
            .bind((now - Duration::days(seen_days_ago)).to_rfc3339())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO push_tokens (device_id, token, platform, updated_at) VALUES ('daily', 't', 'fcm', '')")
            .execute(&pool)
            .await
            .unwrap();
        for (id, device) in [("n1", "daily"), ("n2", "daily"), ("n3", "harness")] {
            sqlx::query(
                "INSERT INTO notifications (id, device_id, category, title, body, timestamp) \
                 VALUES (?, ?, 'info', 't', 'b', '')",
            )
            .bind(id)
            .bind(device)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE notifications SET fetched_at = datetime('now'), wakes = 1 WHERE id = 'n1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', datetime('now'), datetime('now'))")
            .execute(&pool)
            .await
            .unwrap();
        for (id, role) in [("m1", "user"), ("m2", "assistant"), ("m3", "user")] {
            sqlx::query(
                "INSERT INTO session_messages (id, session_id, role, content, created_at) \
                 VALUES (?, 's1', ?, 'x', datetime('now'))",
            )
            .bind(id)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        }
        for (id, note) in [
            ("m4", r#"{"interrupted":true}"#),
            ("m5", "not json"),
            ("m6", r#"{"spoken":true}"#),
        ] {
            sqlx::query(
                "INSERT INTO session_messages (id, session_id, role, content, created_at, note_json) \
                 VALUES (?, 's1', 'user', 'x', datetime('now'), ?)",
            )
            .bind(id)
            .bind(note)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO event_log (source, message, metadata) VALUES ('giap::trace', 'stop', '{\"kind\":\"shutdown\"}')")
            .execute(&db.logs)
            .await
            .unwrap();
        std::fs::create_dir_all(tmp.path().join("secrets")).unwrap();
        std::fs::write(tmp.path().join(ANDROID_PUSH_KEY), "{}").unwrap();

        let report = report(&pool, &db.logs, tmp.path(), 7, 14, now)
            .await
            .unwrap();
        assert_eq!(
            (
                report.notices.queued,
                report.notices.woken,
                report.notices.fetched
            ),
            (2, 1, 1),
            "the harness's notice is left out"
        );
        assert_eq!(
            (report.turns.asked, report.turns.answered),
            (4, 1),
            "only the request the person cut is not counted as left without a reply"
        );
        assert_eq!(
            (
                report.phones.paired,
                report.phones.test,
                report.phones.unseen,
                report.phones.with_push_token
            ),
            (3, 1, 1, 1)
        );
        assert_eq!(report.stops, 1);
        assert!(report.android_push_key && !report.apple_push_key);
        assert!(report.outages.is_empty());
    }

    async fn announce(db: &Database, id: &str, at: &str, audience: &str, data: &str) {
        sqlx::query(
            "INSERT INTO notification_history \
             (id, audience, category, title, body, timestamp, data, created_at) \
             VALUES (?, ?, 'info', 't', 'b', '', NULLIF(?, ''), ?)",
        )
        .bind(id)
        .bind(audience)
        .bind(data)
        .bind(at)
        .execute(&db.system)
        .await
        .unwrap();
    }

    async fn record(db: &Database, at: &str, metadata: &str) {
        sqlx::query(
            "INSERT INTO event_log (timestamp, source, message, metadata) \
             VALUES (?, 'giap::trace', 'm', ?)",
        )
        .bind(at)
        .bind(metadata)
        .execute(&db.logs)
        .await
        .unwrap();
    }

    fn listed(report: &ReliabilityReport) -> Vec<(OutageKind, String, Option<u64>)> {
        let row = |cut: &PastOutage| (cut.kind, cut.ended_at.to_rfc3339(), cut.lasted_secs);
        report.outages.iter().map(row).collect()
    }

    /// Rows as a Pond wrote them before they named the cut's end.
    #[tokio::test]
    async fn the_report_lists_each_power_and_internet_cut_once_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::init(tmp.path()).await.unwrap();
        let now: DateTime<Utc> = "2026-12-24T12:00:00Z".parse().unwrap();
        let announced = [
            // Told by a Pond that did not yet record cuts, so nobody knows how long it lasted.
            (
                "old",
                "2026-12-20 06:00:00",
                "household",
                r#"{"kind":"pond_lost_power"}"#,
            ),
            (
                "both",
                "2026-12-23 08:00:01",
                "household",
                r#"{"kind":"pond_lost_internet","lasted_secs":540}"#,
            ),
            (
                "last month",
                "2026-11-20 06:00:00",
                "household",
                r#"{"kind":"pond_lost_power"}"#,
            ),
            (
                "other",
                "2026-12-23 09:00:00",
                "household",
                r#"{"kind":"disk_low"}"#,
            ),
            ("no data", "2026-12-23 09:00:00", "household", ""),
            // Only the household's own notice speaks for the Pond.
            (
                "one phone's",
                "2026-12-23 10:00:00",
                "devices",
                r#"{"kind":"pond_lost_power"}"#,
            ),
        ];
        for (id, at, audience, data) in announced {
            announce(&db, id, at, audience, data).await;
        }
        let recorded = [
            (
                "2026-12-23 08:00:00",
                r#"{"kind":"pond_outage","notice":"pond_lost_internet","lasted_secs":540}"#,
            ),
            // The household mutes system notices, so this one was never announced.
            (
                "2026-12-24 07:12:00",
                r#"{"kind":"pond_outage","notice":"pond_lost_power","lasted_secs":7200}"#,
            ),
            ("2026-12-24 07:12:05", r#"{"kind":"shutdown"}"#),
        ];
        for (at, metadata) in recorded {
            record(&db, at, metadata).await;
        }

        let report = report(&db.system, &db.logs, tmp.path(), 7, 14, now)
            .await
            .unwrap();
        assert_eq!(
            listed(&report),
            [
                (
                    OutageKind::Power,
                    "2026-12-24T07:12:00+00:00".to_string(),
                    Some(7_200)
                ),
                (
                    OutageKind::Internet,
                    "2026-12-23T08:00:01+00:00".to_string(),
                    Some(540)
                ),
                (
                    OutageKind::Power,
                    "2026-12-20T06:00:00+00:00".to_string(),
                    None
                ),
            ]
        );
    }

    /// The board's clock restarts where the power cut left it, so a row can be written hours, or
    /// days, before the moment it tells of.
    #[tokio::test]
    async fn a_cut_ended_when_its_row_says_and_not_when_the_row_was_written() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::init(tmp.path()).await.unwrap();
        let now: DateTime<Utc> = "2026-12-24T12:00:00Z".parse().unwrap();
        let unix = |at: &str| at.parse::<DateTime<Utc>>().unwrap().timestamp();

        // Timed by the coordinator while the Pond's own clock was still ten days behind.
        let timed = unix("2026-12-24T07:10:00Z");
        let behind = "2026-12-14 02:01:00";
        record(
            &db,
            behind,
            &format!(
                r#"{{"kind":"pond_outage","notice":"pond_lost_power","ended_at_unix":{timed},"lasted_secs":18000}}"#
            ),
        )
        .await;
        announce(
            &db,
            "timed",
            behind,
            "household",
            &format!(r#"{{"kind":"pond_lost_power","ended_at_unix":{timed},"lasted_secs":18000}}"#),
        )
        .await;

        // Announced by a clock four hours behind, and recorded once that was put right.
        let dated = unix("2026-12-22T09:30:00Z");
        announce(
            &db,
            "untimed",
            "2026-12-22 05:31:00",
            "household",
            r#"{"kind":"pond_lost_power","ended_at_unix":null}"#,
        )
        .await;
        record(
            &db,
            "2026-12-22 09:52:00",
            &format!(
                r#"{{"kind":"pond_outage","notice":"pond_lost_power","ended_at_unix":{dated}}}"#
            ),
        )
        .await;

        let report = report(&db.system, &db.logs, tmp.path(), 7, 14, now)
            .await
            .unwrap();
        assert_eq!(
            listed(&report),
            [
                (
                    OutageKind::Power,
                    "2026-12-24T07:10:00+00:00".to_string(),
                    Some(18_000)
                ),
                (
                    OutageKind::Power,
                    "2026-12-22T09:30:00+00:00".to_string(),
                    None
                ),
            ]
        );
    }
}
