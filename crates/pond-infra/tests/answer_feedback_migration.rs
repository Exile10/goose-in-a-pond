//! Votes move off the message and onto the member who cast them, on a pond that already holds
//! some: a member's own conversation tells whose a vote was, nobody's conversation does not.

use pond_core::user_data::ports::session_storage::SessionStorage;
use pond_infra::db::Database;
use pond_infra::sqlite_session_storage::SqliteSessionStorage;

const ANSWER_FEEDBACK: i64 = 128;

#[tokio::test]
async fn votes_move_to_the_conversations_member() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = Database::connect(&tmp.path().join("pond_system.db"))
        .await
        .unwrap();
    let mut before = sqlx::migrate!("migrations/system");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < ANSWER_FEEDBACK)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&pool).await.unwrap();
    for sql in [
        "INSERT INTO profiles (id, display_name, avatar_emoji, preferences) \
         VALUES ('ada', 'Ada', 'duck', '{}')",
        "INSERT INTO sessions (id, title, profile_id, created_at, updated_at) VALUES \
         ('hers', 'The beans', 'ada', datetime('now'), datetime('now')), \
         ('open', 'The gate', NULL, datetime('now'), datetime('now'))",
        "INSERT INTO session_messages (id, session_id, role, content, created_at, liked, note_json) \
         VALUES \
         ('q', 'hers', 'user', 'Is it dry?', '2026-12-01 08:00:00', 1, NULL), \
         ('up', 'hers', 'assistant', 'It is dry.', '2026-12-01 08:00:01', 1, NULL), \
         ('down', 'hers', 'assistant', 'It is wet.', '2026-12-01 08:00:02', 0, 'not json'), \
         ('none', 'hers', 'assistant', 'It is so.', '2026-12-01 08:00:03', NULL, NULL), \
         ('cut', 'hers', 'assistant', 'It', '2026-12-01 08:00:04', 1, '{\"interrupted\":true}'), \
         ('nobodys', 'open', 'assistant', 'It is shut.', '2026-12-01 08:00:05', 1, NULL)",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    sqlx::migrate!("migrations/system")
        .run(&pool)
        .await
        .unwrap();

    let votes: Vec<(String, String, bool, String)> = sqlx::query_as(
        "SELECT message_id, profile_id, liked, created_at FROM answer_votes ORDER BY message_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let hers = |id: &str, liked: bool, at: &str| {
        (id.to_string(), "ada".to_string(), liked, at.to_string())
    };
    assert_eq!(
        votes,
        [
            hers("down", false, "2026-12-01 08:00:02"),
            hers("up", true, "2026-12-01 08:00:01"),
        ]
    );
    let old_column: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('session_messages') WHERE name = 'liked'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(old_column, 0, "no vote is left where every member reads it");

    let storage = SqliteSessionStorage::new(pool);
    assert_eq!(storage.get_messages("hers").await.unwrap().len(), 5);
    assert_eq!(storage.get_messages("open").await.unwrap().len(), 1);
}
