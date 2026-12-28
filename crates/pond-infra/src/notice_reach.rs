//! Which notices a guest's phone, or one linked to nobody, may be sent and shown, as SQL the queue,
//! the history and the recipients share, and which context items, notes, memories and recalled rows a guest
//! may be shown. Read from the rows each time, so a changed role or a phone linked later counts at
//! once.

use pond_core::context::domain::SourceKind;
use pond_core::mcp::domain::notice_delivery::OWN_SUMMARY_PREFIX;

/// Whether the device `device` (a SQL expression) belongs to somebody who lives here, as
/// `pond-api`'s `member_access.rs` has it: a member who is no guest, the pairing lock's owner
/// whatever their role says, and nobody at all where the home has one member or none.
pub(crate) fn lives_here(device: &str) -> String {
    format!(
        "(CASE WHEN (SELECT profile_id FROM devices WHERE id = {device}) IS NULL \
              THEN (SELECT COUNT(*) FROM profiles) <= 1 \
              ELSE EXISTS (SELECT 1 FROM profiles p JOIN devices own ON own.profile_id = p.id \
                           WHERE own.id = {device} \
                             AND (p.role != 'guest' \
                                  OR p.id = (SELECT owner_profile_id FROM pairing_lock WHERE id = 1))) \
         END)"
    )
}

/// Whether the member `member` (a SQL expression) is a guest now; the pairing lock's owner never is.
/// `schema` is the system tables' prefix, empty where the connection has them as its own.
pub(crate) fn is_a_guest(schema: &str, member: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM {schema}profiles g WHERE g.id = {member} AND g.role = 'guest' \
                 AND g.id IS NOT (SELECT owner_profile_id FROM {schema}pairing_lock WHERE id = 1))"
    )
}

/// Whether a context item or source is a guest's record of the home, which nobody is shown while
/// its owner is a guest: `SourceKind::shows_the_home` as SQL, over its kind and its owner.
pub(crate) fn is_a_guests_view_of_the_home(schema: &str, kind: &str, owner: &str) -> String {
    let kinds: Vec<String> = SourceKind::ALL
        .into_iter()
        .filter(SourceKind::shows_the_home)
        .map(|k| format!("'{}'", k.as_str()))
        .collect();
    format!(
        "({kind} IN ({}) AND {})",
        kinds.join(", "),
        is_a_guest(schema, owner)
    )
}

/// Whether the history notice `notice`, recorded for `device`, was addressed to it or its member
/// rather than being its copy of household words: `is_household_copy` as SQL.
pub(crate) fn is_no_household_copy(notice: &str, device: &str) -> String {
    format!("substr({notice}, -length({device}) - 1) != ':' || {device}")
}

/// Whether the queued copy `copy` for `device` was addressed to that device or its member. Only the
/// history says whom a notice was for, so a copy it does not know is taken for the household's. The
/// quiet-hours summary is in no history, and its id says when all it repeats was the phone's own.
pub(crate) fn addressed_to(copy: &str, device: &str) -> String {
    let own = is_no_household_copy("h.id", "x.device_id");
    let summary = OWN_SUMMARY_PREFIX.len();
    format!(
        "(EXISTS (SELECT 1 FROM notification_history_recipients x \
                  JOIN notification_history h ON h.id = x.notification_id \
                  WHERE x.device_id = {device} AND h.audience = 'devices' \
                    AND {copy} IN (h.id, h.id || ':' || x.device_id) AND {own}) \
          OR (substr({copy}, 1, {summary}) = '{OWN_SUMMARY_PREFIX}' \
              AND substr({copy}, -length({device}) - 1) = '-' || {device}))"
    )
}

#[cfg(test)]
pub(crate) mod fixtures {
    use sqlx::{Pool, Sqlite};

    /// Jerry (the owner), Liz (a member) and Ada (a guest), with a phone each, and a kitchen tablet
    /// linked to nobody. Each phone's id is `phone-` and the name.
    pub(crate) async fn household(pool: &Pool<Sqlite>) {
        for (who, role) in [("jerry", "owner"), ("liz", "member"), ("ada", "guest")] {
            sqlx::query(
                "INSERT INTO profiles (id, display_name, avatar_emoji, role) VALUES (?, ?, '', ?)",
            )
            .bind(who)
            .bind(who)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
            phone(pool, &format!("phone-{who}"), Some(who)).await;
        }
        phone(pool, "tablet", None).await;
    }

    pub(crate) async fn phone(pool: &Pool<Sqlite>, id: &str, member: Option<&str>) {
        sqlx::query(
            "INSERT INTO devices (id, name, device_type, profile_id) VALUES (?, ?, 'gotg', ?)",
        )
        .bind(id)
        .bind(id)
        .bind(member)
        .execute(pool)
        .await
        .unwrap();
    }

    pub(crate) async fn set_role(pool: &Pool<Sqlite>, member: &str, role: &str) {
        sqlx::query("UPDATE profiles SET role = ? WHERE id = ?")
            .bind(role)
            .bind(member)
            .execute(pool)
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use sqlx::{Pool, Sqlite};

    async fn at_home(pool: &Pool<Sqlite>, device: &str) -> bool {
        sqlx::query_scalar(&format!("SELECT {}", lives_here("?1")))
            .bind(device)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_guest_and_a_phone_nobody_owns_do_not_live_here_until_that_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = Database::init(tmp.path()).await.unwrap().system.clone();
        fixtures::phone(&pool, "tablet-alone", None).await;
        assert!(
            at_home(&pool, "tablet-alone").await,
            "nobody else lives here"
        );

        fixtures::household(&pool).await;
        for (phone, expected) in [
            ("phone-jerry", true),
            ("phone-liz", true),
            ("phone-ada", false),
            ("tablet", false),
            ("no-such-phone", false),
        ] {
            assert_eq!(at_home(&pool, phone).await, expected, "{phone}");
        }

        fixtures::set_role(&pool, "ada", "member").await;
        assert!(
            at_home(&pool, "phone-ada").await,
            "a changed role counts at once"
        );
        sqlx::query("UPDATE devices SET profile_id = 'liz' WHERE id = 'tablet'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(at_home(&pool, "tablet").await, "so does a link made later");

        // The seat says who the owner is, whatever their role reads.
        fixtures::set_role(&pool, "jerry", "guest").await;
        assert!(!at_home(&pool, "phone-jerry").await);
        sqlx::query("UPDATE pairing_lock SET owner_profile_id = 'jerry' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(at_home(&pool, "phone-jerry").await);
        let is_a_guest = format!("SELECT {}", is_a_guest("", "?1"));
        for (who, expected) in [
            ("ada", false),
            ("liz", false),
            ("jerry", false),
            ("no-such-member", false),
        ] {
            let guest: bool = sqlx::query_scalar(&is_a_guest)
                .bind(who)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(guest, expected, "{who}");
        }
        fixtures::set_role(&pool, "ada", "guest").await;
        let guest: bool = sqlx::query_scalar(&is_a_guest)
            .bind("ada")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(guest);
    }
}
