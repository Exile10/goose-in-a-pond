//! The table of phones' message ids added to a pond that already holds conversations: they stay,
//! and what was cut before the upgrade is still a turn the pond may answer again.

use pond_core::user_data::ports::session_storage::SessionStorage;
use pond_infra::db::Database;
use pond_infra::sqlite_session_storage::SqliteSessionStorage;

const CHAT_SENDS: i64 = 127;

#[tokio::test]
async fn the_message_id_table_joins_a_pond_with_conversations() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = Database::connect(&tmp.path().join("pond_system.db"))
        .await
        .unwrap();
    let mut before = sqlx::migrate!("migrations/system");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < CHAT_SENDS)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&pool).await.unwrap();
    for sql in [
        "INSERT INTO sessions (id, title, created_at, updated_at) \
         VALUES ('s', 'The fence', datetime('now'), datetime('now'))",
        "INSERT INTO session_messages (id, session_id, role, content, created_at) \
         VALUES ('m1', 's', 'user', 'Is the fence up?', datetime('now'))",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    sqlx::migrate!("migrations/system")
        .run(&pool)
        .await
        .unwrap();

    let storage = SqliteSessionStorage::new(pool);
    let kept = storage.get_messages("s").await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].message.content, "Is the fence up?");
    assert_eq!(storage.find_send("phone", "m1").await.unwrap(), None);
    let since = chrono::Utc::now() - chrono::Duration::minutes(5);
    let cut = storage.cut_turns(since).await.unwrap();
    assert_eq!(cut.len(), 1, "{cut:?}");
    assert!(storage.cut_sends().await.unwrap().is_empty());
}
