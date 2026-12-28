//! SQLite-backed [`PhoneLinks`] over the `phone_presence_links` table (migration 0124).

use std::collections::HashSet;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use pond_core::user_data::domain::phone_presence::PhoneLink;
use pond_core::user_data::ports::phone_presence::PhoneLinks;
use sqlx::{Pool, Row, Sqlite};

use crate::notice_reach::is_a_guest;

pub struct SqlitePhoneLinks {
    pool: Pool<Sqlite>,
}

impl SqlitePhoneLinks {
    pub fn new(pool: Pool<Sqlite>) -> Self {
        Self { pool }
    }

    /// The devices whose link is a guest's: made for one, or on a phone that is one's now.
    pub async fn guests_devices(&self) -> Result<HashSet<String>> {
        let devices: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT l.device_id FROM phone_presence_links l \
             LEFT JOIN devices d ON d.id = l.device_id WHERE {} OR {}",
            is_a_guest("", "l.profile_id"),
            is_a_guest("", "d.profile_id"),
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(devices.into_iter().collect())
    }
}

const COLUMNS: &str = "device_id, profile_id, bluetooth_address, bluetooth_name, linked_at";

fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<PhoneLink> {
    let linked_at: String = row.try_get("linked_at")?;
    Ok(PhoneLink {
        device_id: row.try_get("device_id")?,
        profile_id: row.try_get("profile_id")?,
        bluetooth_address: row.try_get("bluetooth_address")?,
        bluetooth_name: row.try_get("bluetooth_name")?,
        linked_at: DateTime::parse_from_rfc3339(&linked_at)
            .with_context(|| format!("a stored phone link time is not RFC 3339: {linked_at}"))?
            .with_timezone(&Utc),
    })
}

#[async_trait]
impl PhoneLinks for SqlitePhoneLinks {
    async fn link(&self, link: &PhoneLink) -> Result<()> {
        sqlx::query(
            "INSERT INTO phone_presence_links (device_id, profile_id, bluetooth_address, bluetooth_name, linked_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(device_id) DO UPDATE SET profile_id = excluded.profile_id, \
               bluetooth_address = excluded.bluetooth_address, bluetooth_name = excluded.bluetooth_name, \
               linked_at = excluded.linked_at",
        )
        .bind(&link.device_id)
        .bind(&link.profile_id)
        .bind(&link.bluetooth_address)
        .bind(&link.bluetooth_name)
        .bind(link.linked_at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn unlink(&self, device_id: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM phone_presence_links WHERE device_id = ?")
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    async fn link_for(&self, device_id: &str) -> Result<Option<PhoneLink>> {
        sqlx::query(&format!(
            "SELECT {COLUMNS} FROM phone_presence_links WHERE device_id = ?"
        ))
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
    }

    async fn links(&self) -> Result<Vec<PhoneLink>> {
        sqlx::query(&format!(
            "SELECT {COLUMNS} FROM phone_presence_links ORDER BY linked_at"
        ))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(from_row)
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::sqlite_profile::SqliteProfileRepository;
    use pond_core::user_data::domain::profile::CreateProfileRequest;
    use pond_core::user_data::ports::profile::ProfileRepository;
    use tempfile::tempdir;

    async fn setup() -> (SqlitePhoneLinks, String, Pool<Sqlite>, tempfile::TempDir) {
        let tmp = tempdir().unwrap();
        let db = Database::init(tmp.path()).await.unwrap();
        let member = SqliteProfileRepository::new(db.system.clone())
            .create(CreateProfileRequest {
                display_name: "Emmanuel".to_string(),
                avatar_emoji: "E".to_string(),
            })
            .await
            .unwrap()
            .id;
        sqlx::query(
            "INSERT INTO devices (id, name, device_type, created_at, updated_at) \
             VALUES ('phone-1', 'Emmanuel''s A57', 'mobile', datetime('now'), datetime('now'))",
        )
        .execute(&db.system)
        .await
        .unwrap();
        (
            SqlitePhoneLinks::new(db.system.clone()),
            member,
            db.system.clone(),
            tmp,
        )
    }

    fn link(member: &str, address: &str) -> PhoneLink {
        PhoneLink {
            device_id: "phone-1".into(),
            profile_id: member.into(),
            bluetooth_address: address.into(),
            bluetooth_name: "Emmanuel's A57".into(),
            linked_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn a_link_is_stored_replaced_and_removed() {
        let (links, member, _, _tmp) = setup().await;
        links
            .link(&link(&member, "70:4E:E0:F4:2E:EC"))
            .await
            .unwrap();
        links
            .link(&link(&member, "70:4E:E0:F4:2E:ED"))
            .await
            .unwrap();
        let all = links.links().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].bluetooth_address, "70:4E:E0:F4:2E:ED");
        assert_eq!(
            links.link_for("phone-1").await.unwrap(),
            Some(all[0].clone())
        );
        assert!(links.unlink("phone-1").await.unwrap());
        assert!(!links.unlink("phone-1").await.unwrap());
    }

    #[tokio::test]
    async fn a_link_is_a_guests_by_who_made_it_or_whose_phone_it_is_now() {
        use crate::notice_reach::fixtures::{household, set_role};
        let tmp = tempdir().unwrap();
        let pool = Database::init(tmp.path()).await.unwrap().system.clone();
        household(&pool).await;
        let links = SqlitePhoneLinks::new(pool.clone());
        for who in ["jerry", "liz", "ada"] {
            let mut theirs = link(who, "70:4E:E0:F4:2E:EC");
            theirs.device_id = format!("phone-{who}");
            links.link(&theirs).await.unwrap();
        }
        let ada = HashSet::from(["phone-ada".to_string()]);
        assert_eq!(links.guests_devices().await.unwrap(), ada);

        set_role(&pool, "ada", "member").await;
        assert!(links.guests_devices().await.unwrap().is_empty());

        set_role(&pool, "ada", "guest").await;
        sqlx::query("UPDATE devices SET profile_id = 'ada' WHERE id = 'phone-liz'")
            .execute(&pool)
            .await
            .unwrap();
        let both = HashSet::from(["phone-ada".to_string(), "phone-liz".to_string()]);
        assert_eq!(links.guests_devices().await.unwrap(), both);
    }

    #[tokio::test]
    async fn removing_the_phone_removes_its_link() {
        let (links, member, pool, _tmp) = setup().await;
        links
            .link(&link(&member, "70:4E:E0:F4:2E:EC"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM devices WHERE id = 'phone-1'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(links.links().await.unwrap().is_empty());
    }
}
