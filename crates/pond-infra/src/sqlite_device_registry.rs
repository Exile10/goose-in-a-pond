//! SQLite-backed implementation of `DeviceRegistry` over the `devices` table.
//!
//! Timestamps are written as RFC 3339 and read leniently: older rows hold naive UTC.
//! Online means heard from within the threshold and not marked offline since (`is_online`), so
//! every device source must refresh `last_seen` periodically, not only on events.
//!
//! A phone's app sends its heartbeat only while it is open, so its last contact is also read from
//! the use of its session token, as phone retirement does. Other clients keep their row's time: the
//! retirement of old dashboards goes by when each was last open.

use anyhow::Result;
use async_trait::async_trait;
use chrono::{Duration, Utc};
use pond_core::user_data::ports::device_registry::{
    Device, DeviceRegistry, RegisterDeviceRequest, UpdateDeviceRequest, PHONE_DEVICE_TYPE,
};
use serde_json;
use sqlx::{Pool, Sqlite};
use uuid::Uuid;

/// Well above how rarely a source reports: a phone's token use is recorded about once a minute, and
/// the app and the Matter bridge send a heartbeat every one to two minutes.
const ONLINE_THRESHOLD_SECS: i64 = 300;

/// Reads [`DeviceRow`]s; its one parameter is [`PHONE_DEVICE_TYPE`].
const SELECT_DEVICES: &str =
    "SELECT d.id, d.name, d.hostname, d.device_type, d.ip_address, d.capabilities, d.created_at, \
     d.last_seen, d.is_online, d.room_id, \
     (SELECT MAX(t.last_seen_at) FROM session_tokens t \
      WHERE d.device_type = ? AND t.device_id = d.id AND t.revoked_at IS NULL) AS token_seen \
     FROM devices d";

pub struct SqliteDeviceRegistry {
    pool: Pool<Sqlite>,
}

impl SqliteDeviceRegistry {
    pub fn new(pool: Pool<Sqlite>) -> Self {
        Self { pool }
    }

    /// Writes a new row, seen now or never.
    async fn insert(&self, request: RegisterDeviceRequest, seen: bool) -> Result<Device> {
        let id = request.id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let caps_json = serde_json::to_string(&request.capabilities)?;
        let now_str = Utc::now().to_rfc3339();
        let last_seen = seen.then(|| now_str.clone());

        sqlx::query(
            "INSERT INTO devices (id, name, hostname, device_type, ip_address, capabilities, \
             is_online, created_at, updated_at, last_seen, room_id) \
             VALUES (?, ?, ?, ?, NULL, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&request.name)
        .bind(&request.hostname)
        .bind(&request.device_type)
        .bind(&caps_json)
        .bind(seen)
        .bind(&now_str)
        .bind(&now_str)
        .bind(&last_seen)
        .bind(&request.room_id)
        .execute(&self.pool)
        .await?;

        Ok(Device {
            id,
            name: request.name,
            device_type: request.device_type,
            hostname: request.hostname,
            ip_address: None,
            capabilities: request.capabilities,
            registered_at: now_str,
            last_seen,
            is_online: seen,
            room_id: request.room_id,
        })
    }
}

// ── Row helper ────────────────────────────────────────────────────────────────

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: String,
    name: String,
    hostname: Option<String>,
    device_type: String,
    ip_address: Option<String>,
    capabilities: String,
    created_at: String,
    last_seen: Option<String>,
    room_id: Option<String>,
    is_online: bool,
    /// When a phone last used a live session token; never set for another kind of device.
    token_seen: Option<String>,
}

/// Parses RFC 3339 or legacy naive UTC; an unparseable `last_seen` would pin a device offline.
fn parse_stored(value: &str) -> Option<chrono::DateTime<Utc>> {
    if let Ok(fixed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(fixed.with_timezone(&Utc));
    }
    // Naive: legacy rows, UTC by construction.
    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Always emit an offset: the desktop's `new Date(...)` reads zoneless strings as local time.
fn as_instant(value: &str) -> String {
    parse_stored(value).map_or_else(|| value.to_string(), |t| t.to_rfc3339())
}

fn row_to_device(row: DeviceRow) -> Device {
    let capabilities: Vec<String> = serde_json::from_str(&row.capabilities).unwrap_or_default();

    // The later of the two, compared as times: old rows hold another text format.
    let stored = row.last_seen.as_deref().and_then(parse_stored);
    let contact = row.token_seen.as_deref().and_then(parse_stored);
    let seen = stored.max(contact);
    // An absent or corrupt timestamp reads as offline.
    let is_online = row.is_online
        && seen.is_some_and(|last| Utc::now() - last < Duration::seconds(ONLINE_THRESHOLD_SECS));

    Device {
        id: row.id,
        name: row.name,
        device_type: row.device_type,
        hostname: row.hostname,
        ip_address: row.ip_address,
        capabilities,
        registered_at: as_instant(&row.created_at),
        // An unreadable time is passed on as it is stored.
        last_seen: seen.map(|at| at.to_rfc3339()).or(row.last_seen),
        is_online,
        room_id: row.room_id,
    }
}

#[async_trait]
impl DeviceRegistry for SqliteDeviceRegistry {
    async fn register(&self, request: RegisterDeviceRequest) -> Result<Device> {
        self.insert(request, true).await
    }

    async fn register_unseen(&self, request: RegisterDeviceRequest) -> Result<Device> {
        self.insert(request, false).await
    }

    async fn list_devices(&self) -> Result<Vec<Device>> {
        let sql = format!("{SELECT_DEVICES} ORDER BY d.created_at ASC");
        let rows: Vec<DeviceRow> = sqlx::query_as(&sql)
            .bind(PHONE_DEVICE_TYPE)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(row_to_device).collect())
    }

    async fn get_device(&self, device_id: &str) -> Result<Option<Device>> {
        let sql = format!("{SELECT_DEVICES} WHERE d.id = ?");
        let row: Option<DeviceRow> = sqlx::query_as(&sql)
            .bind(PHONE_DEVICE_TYPE)
            .bind(device_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(row_to_device))
    }

    async fn unregister(&self, device_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM devices WHERE id = ?")
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn rename(&self, device_id: &str, name: &str) -> Result<()> {
        let now_str = Utc::now().to_rfc3339();
        sqlx::query("UPDATE devices SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(&now_str)
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn heartbeat(&self, device_id: &str) -> Result<()> {
        let now_str = Utc::now().to_rfc3339();
        sqlx::query("UPDATE devices SET last_seen = ?, is_online = 1, updated_at = ? WHERE id = ?")
            .bind(&now_str)
            .bind(&now_str)
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn set_offline(&self, device_id: &str) -> Result<()> {
        // Only the flag: `last_seen` stays when the device was really heard from.
        sqlx::query("UPDATE devices SET is_online = 0, updated_at = ? WHERE id = ?")
            .bind(Utc::now().to_rfc3339())
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update(&self, device_id: &str, request: UpdateDeviceRequest) -> Result<Device> {
        let now_str = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE devices SET name = ?, hostname = ?, room_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&request.name)
        .bind(&request.hostname)
        .bind(&request.room_id)
        .bind(&now_str)
        .bind(device_id)
        .execute(&self.pool)
        .await?;
        self.get_device(device_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("device '{device_id}' not found after update"))
    }

    async fn set_discovered_profile(
        &self,
        device_id: &str,
        device_type: &str,
        capabilities: &[String],
    ) -> Result<()> {
        // Leaves name/hostname/room_id alone: they are user-configured, and this runs on every sync.
        let caps_json = serde_json::to_string(capabilities)?;
        let now_str = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE devices SET device_type = ?, capabilities = ?, updated_at = ? WHERE id = ?",
        )
        .bind(device_type)
        .bind(&caps_json)
        .bind(&now_str)
        .bind(device_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use tempfile::tempdir;

    async fn make_registry() -> (SqliteDeviceRegistry, Pool<Sqlite>, tempfile::TempDir) {
        let tmp = tempdir().unwrap();
        let db = Database::init(tmp.path()).await.unwrap();
        (SqliteDeviceRegistry::new(db.system.clone()), db.system, tmp)
    }

    /// A device's `room_id` is a foreign key, so tests that set one need a real row to point at.
    async fn make_room(pool: &Pool<Sqlite>, id: &str, name: &str) -> String {
        sqlx::query("INSERT INTO rooms (id, name) VALUES (?, ?)")
            .bind(id)
            .bind(name)
            .execute(pool)
            .await
            .unwrap();
        id.to_string()
    }

    fn req(name: &str) -> RegisterDeviceRequest {
        RegisterDeviceRequest {
            id: None,
            name: name.to_string(),
            device_type: "gotg".to_string(),
            hostname: Some("phone.local".to_string()),
            capabilities: vec!["chat".to_string(), "tts".to_string()],
            room_id: None,
        }
    }

    #[tokio::test]
    async fn register_and_list() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("My Phone")).await.unwrap();
        assert_eq!(dev.name, "My Phone");
        assert!(dev.is_online); // just registered

        let devices = reg.list_devices().await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].capabilities, vec!["chat", "tts"]);
    }

    #[tokio::test]
    async fn get_device_returns_none_for_unknown() {
        let (reg, _pool, _tmp) = make_registry().await;
        let result = reg.get_device("nonexistent").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn unregister_removes_device() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Phone")).await.unwrap();
        reg.unregister(&dev.id).await.unwrap();
        assert!(reg.get_device(&dev.id).await.unwrap().is_none());
    }

    #[test]
    fn a_timestamp_is_understood_whichever_way_it_was_written() {
        // Legacy rows: naive UTC.
        let naive = parse_stored("2026-08-17 21:40:55").expect("naive UTC parses");
        assert_eq!(naive.to_rfc3339(), "2026-08-17T21:40:55+00:00");

        let rfc = parse_stored("2026-07-25T01:09:58.212087+00:00").expect("rfc3339 parses");
        assert_eq!(rfc.to_rfc3339(), "2026-07-25T01:09:58.212087+00:00");

        // An offset is honoured rather than ignored.
        let offset = parse_stored("2026-08-17T21:40:55+03:00").expect("an offset parses");
        assert_eq!(offset.to_rfc3339(), "2026-08-17T18:40:55+00:00");

        assert!(parse_stored("").is_none());
        assert!(parse_stored("whenever").is_none());
    }

    #[test]
    fn what_leaves_this_layer_states_its_offset() {
        assert_eq!(
            as_instant("2026-08-17 21:40:55"),
            "2026-08-17T21:40:55+00:00"
        );
        assert_eq!(
            as_instant("2026-07-25T01:09:58.212087+00:00"),
            "2026-07-25T01:09:58.212087+00:00"
        );
        // Unrecognisable: kept verbatim rather than replaced with a made-up time.
        assert_eq!(as_instant("whenever"), "whenever");
    }

    #[tokio::test]
    async fn heartbeat_updates_last_seen() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Phone")).await.unwrap();
        reg.heartbeat(&dev.id).await.unwrap();
        let updated = reg.get_device(&dev.id).await.unwrap().unwrap();
        assert!(updated.last_seen.is_some());
        assert!(updated.is_online);
    }

    /// Stable ids let bridge re-syncs address the same row instead of duplicating it.
    #[tokio::test]
    async fn register_honours_caller_supplied_stable_id() {
        let (reg, _pool, _tmp) = make_registry().await;
        let with_id = RegisterDeviceRequest {
            id: Some("matter-2".to_string()),
            ..req("Virtual OnOff Light")
        };
        let dev = reg.register(with_id).await.unwrap();
        assert_eq!(dev.id, "matter-2");
        assert!(reg.get_device("matter-2").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn register_persists_room() {
        let (reg, pool, _tmp) = make_registry().await;
        let room_id = make_room(&pool, "room-living", "Living Room").await;
        let with_room = RegisterDeviceRequest {
            id: None,
            room_id: Some(room_id.clone()),
            ..req("Living Room Lamp")
        };
        let dev = reg.register(with_room).await.unwrap();
        assert_eq!(dev.room_id.as_deref(), Some("room-living"));

        let listed = reg.list_devices().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].room_id.as_deref(), Some("room-living"));

        let fetched = reg.get_device(&dev.id).await.unwrap().unwrap();
        assert_eq!(fetched.room_id.as_deref(), Some("room-living"));
    }

    #[tokio::test]
    async fn register_without_room_keeps_none() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Roomless")).await.unwrap();
        assert!(dev.room_id.is_none());
        let listed = reg.list_devices().await.unwrap();
        assert!(listed[0].room_id.is_none());
    }

    #[tokio::test]
    async fn set_offline_marks_a_freshly_registered_device_offline() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Phone")).await.unwrap();
        assert!(dev.is_online);

        reg.set_offline(&dev.id).await.unwrap();
        let updated = reg.get_device(&dev.id).await.unwrap().unwrap();
        assert!(!updated.is_online);
    }

    #[tokio::test]
    async fn heartbeat_reverses_a_previous_set_offline() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Phone")).await.unwrap();
        reg.set_offline(&dev.id).await.unwrap();
        assert!(!reg.get_device(&dev.id).await.unwrap().unwrap().is_online);

        reg.heartbeat(&dev.id).await.unwrap();
        assert!(reg.get_device(&dev.id).await.unwrap().unwrap().is_online);
    }

    fn at(value: &str) -> chrono::DateTime<Utc> {
        parse_stored(value).expect("a time")
    }

    async fn row_last_seen(pool: &Pool<Sqlite>, id: &str, value: Option<&str>) {
        sqlx::query("UPDATE devices SET last_seen = ? WHERE id = ?")
            .bind(value)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// A session of `device`'s whose token was last used `minutes_ago`.
    async fn token_used(pool: &Pool<Sqlite>, device: &str, minutes_ago: i64, revoked: bool) {
        let used = (Utc::now() - Duration::minutes(minutes_ago)).to_rfc3339();
        let token = format!("{device}-{minutes_ago}");
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, refresh_hash, device_id, client_id, \
             client_type, created_at, expires_at, refresh_expires_at, last_seen_at, revoked_at) \
             VALUES (?, ?, ?, ?, 'gotg', '', '', '', ?, ?)",
        )
        .bind(&token)
        .bind(format!("refresh-{token}"))
        .bind(device)
        .bind(device)
        .bind(&used)
        .bind(revoked.then_some(&used))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn minutes_since_seen(reg: &SqliteDeviceRegistry, id: &str) -> i64 {
        let device = reg.get_device(id).await.unwrap().unwrap();
        (Utc::now() - at(&device.last_seen.expect("a last seen time"))).num_minutes()
    }

    #[tokio::test]
    async fn marking_a_device_offline_keeps_when_it_was_last_seen() {
        let (reg, _pool, _tmp) = make_registry().await;
        let dev = reg.register(req("Phone")).await.unwrap();
        reg.heartbeat(&dev.id).await.unwrap();
        let before = reg.get_device(&dev.id).await.unwrap().unwrap();

        reg.set_offline(&dev.id).await.unwrap();
        let after = reg.get_device(&dev.id).await.unwrap().unwrap();
        assert!(!after.is_online);
        assert_eq!(after.last_seen, before.last_seen);
    }

    #[tokio::test]
    async fn a_phones_last_contact_counts_when_its_app_was_closed() {
        let (reg, pool, _tmp) = make_registry().await;
        let phone = reg.register(req("Phone")).await.unwrap().id;
        let hours_ago = (Utc::now() - Duration::hours(3)).to_rfc3339();
        row_last_seen(&pool, &phone, Some(&hours_ago)).await;
        assert_eq!(minutes_since_seen(&reg, &phone).await, 180, "no token yet");

        token_used(&pool, &phone, 1, true).await;
        assert_eq!(minutes_since_seen(&reg, &phone).await, 180, "signed out");

        token_used(&pool, &phone, 10, false).await;
        assert_eq!(minutes_since_seen(&reg, &phone).await, 10);
        assert!(!reg.list_devices().await.unwrap()[0].is_online);

        token_used(&pool, &phone, 2, false).await;
        assert!(reg.list_devices().await.unwrap()[0].is_online);

        // Marked offline, it stays so until its app is opened again.
        reg.set_offline(&phone).await.unwrap();
        assert!(!reg.list_devices().await.unwrap()[0].is_online);
        assert_eq!(minutes_since_seen(&reg, &phone).await, 2);
    }

    #[tokio::test]
    async fn an_old_rows_time_is_compared_as_a_time_and_not_as_text() {
        let (reg, pool, _tmp) = make_registry().await;
        let phone = reg.register(req("Phone")).await.unwrap().id;
        // As text the space sorts before the token's "T", so the older time would win.
        let naive = |minutes: i64| {
            (Utc::now() - Duration::minutes(minutes))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };
        token_used(&pool, &phone, 30, false).await;
        row_last_seen(&pool, &phone, Some(&naive(20))).await;
        assert_eq!(minutes_since_seen(&reg, &phone).await, 20);
        row_last_seen(&pool, &phone, Some(&naive(40))).await;
        assert_eq!(minutes_since_seen(&reg, &phone).await, 30);
    }

    #[tokio::test]
    async fn a_dashboard_keeps_its_rows_time() {
        let (reg, pool, _tmp) = make_registry().await;
        let dashboard = RegisterDeviceRequest {
            device_type: "desktop".to_string(),
            ..req("Dashboard")
        };
        let id = reg.register(dashboard).await.unwrap().id;
        let hours_ago = (Utc::now() - Duration::hours(3)).to_rfc3339();
        row_last_seen(&pool, &id, Some(&hours_ago)).await;
        token_used(&pool, &id, 1, false).await;
        assert_eq!(minutes_since_seen(&reg, &id).await, 180);
        assert!(!reg.get_device(&id).await.unwrap().unwrap().is_online);
    }

    #[tokio::test]
    async fn a_device_registered_unseen_is_offline_until_its_first_heartbeat() {
        let (reg, _pool, _tmp) = make_registry().await;
        let lock = RegisterDeviceRequest {
            device_type: "lock".to_string(),
            ..req("Front door")
        };
        let returned = reg.register_unseen(lock).await.unwrap();
        let stored = reg.get_device(&returned.id).await.unwrap().unwrap();
        for device in [&returned, &stored] {
            assert_eq!(device.last_seen, None);
            assert!(!device.is_online);
        }
        assert_eq!(stored.registered_at, returned.registered_at);

        reg.heartbeat(&returned.id).await.unwrap();
        let heard = reg.get_device(&returned.id).await.unwrap().unwrap();
        assert!(heard.is_online && heard.last_seen.is_some());
    }

    #[tokio::test]
    async fn update_changes_name_hostname_and_room() {
        let (reg, pool, _tmp) = make_registry().await;
        make_room(&pool, "room-kitchen", "Kitchen").await;
        let dev = reg.register(req("Old Name")).await.unwrap();

        let updated = reg
            .update(
                &dev.id,
                UpdateDeviceRequest {
                    name: "New Name".to_string(),
                    hostname: Some("new.local".to_string()),
                    room_id: Some("room-kitchen".to_string()),
                },
            )
            .await
            .unwrap();

        assert_eq!(updated.name, "New Name");
        assert_eq!(updated.hostname.as_deref(), Some("new.local"));
        assert_eq!(updated.room_id.as_deref(), Some("room-kitchen"));

        let fetched = reg.get_device(&dev.id).await.unwrap().unwrap();
        assert_eq!(fetched.name, "New Name");
        assert_eq!(fetched.room_id.as_deref(), Some("room-kitchen"));
    }

    #[tokio::test]
    async fn update_unknown_device_errors() {
        let (reg, _pool, _tmp) = make_registry().await;
        let result = reg
            .update(
                "nonexistent",
                UpdateDeviceRequest {
                    name: "Whatever".to_string(),
                    hostname: None,
                    room_id: None,
                },
            )
            .await;
        assert!(result.is_err());
    }
}
