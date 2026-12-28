//! A transaction that reads and then writes has to claim the write lock before it reads.
//!
//! Begun the plain way, it holds only a read snapshot until its first write. If anything else is
//! writing by then, SQLite refuses the write at once and `busy_timeout` never applies, because
//! waiting could not make the snapshot current again. That is how the once-a-minute pass over held
//! notices failed on a pond with a smart lock, whose heartbeat is saved on the same tick.
//!
//! Each case runs while another connection holds the lock for a moment, as that heartbeat does.

use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use pond_core::mcp::ports::notification::Notification;
use pond_core::mcp::ports::notification_queue::NotificationQueueRepository;
use pond_core::shared::domain::cart::CartItem;
use pond_core::shared::ports::cart::CartRepository;
use pond_core::shared::ports::news::NewsStore;
use pond_core::user_data::domain::profile::CreateProfileRequest;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_infra::db::Database;
use pond_infra::sqlite_cart::SqliteCartRepository;
use pond_infra::sqlite_news::SqliteNewsStore;
use pond_infra::sqlite_notification_queue::SqliteNotificationQueue;
use pond_infra::sqlite_profile::SqliteProfileRepository;

/// Well past the time an unblocked call takes, and well inside `busy_timeout`.
const OTHER_WRITER: Duration = Duration::from_millis(200);

async fn pond() -> (Database, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::init(dir.path()).await.unwrap();
    for sql in [
        "INSERT INTO devices (id, name) VALUES ('phone', 'Phone')",
        "INSERT INTO profiles (id, display_name) VALUES ('jerry', 'Jerry')",
    ] {
        sqlx::query(sql).execute(&db.system).await.unwrap();
    }
    (db, dir)
}

/// Runs `work` while another connection is part way through a write.
async fn beside_another_writer<T>(db: &Database, work: impl Future<Output = Result<T>>) -> T {
    let mut other = db.system.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("UPDATE devices SET last_seen = datetime('now') WHERE id = 'phone'")
        .execute(&mut *other)
        .await
        .unwrap();
    let release = async {
        tokio::time::sleep(OTHER_WRITER).await;
        other.commit().await.unwrap();
    };
    let (done, ()) = tokio::join!(work, release);
    done.expect("waits for the other writer instead of failing")
}

#[tokio::test]
async fn held_notices_are_taken() {
    let (db, _dir) = pond().await;
    let queue = SqliteNotificationQueue::new(db.system.clone());
    let notice = Notification {
        id: "n1".into(),
        target: "phone".into(),
        category: "info".into(),
        title: "Hi".into(),
        body: "body".into(),
        timestamp: "2026-12-22T00:00:00Z".into(),
        data: None,
    };
    queue.enqueue_held(notice).await.unwrap();

    let taken = beside_another_writer(&db, queue.take_held()).await;

    assert_eq!(taken.len(), 1);
    assert!(queue.take_held().await.unwrap().is_empty(), "taken once");
}

#[tokio::test]
async fn a_cart_item_is_deleted() {
    let (db, _dir) = pond().await;
    let cart = SqliteCartRepository::new(db.system.clone());
    let now = Utc::now();
    let kettle = CartItem {
        id: "c1".into(),
        owner: "jerry".into(),
        url: "https://shop.example/kettle".into(),
        site: "shop.example".into(),
        every_hours: 6,
        created_at: now,
        updated_at: now,
        ..Default::default()
    };
    assert!(cart.create(&kettle).await.unwrap());

    assert!(beside_another_writer(&db, cart.delete("jerry", "c1")).await);

    assert!(cart.get("jerry", "c1").await.unwrap().is_none());
}

#[tokio::test]
async fn news_topics_are_replaced() {
    let (db, _dir) = pond().await;
    let news = SqliteNewsStore::new(db.system.clone());
    beside_another_writer(&db, news.replace_topics("jerry", &[])).await;
}

#[tokio::test]
async fn a_profile_is_created() {
    let (db, _dir) = pond().await;
    let profiles = SqliteProfileRepository::new(db.system.clone());
    let request = CreateProfileRequest {
        display_name: "Liz".into(),
        avatar_emoji: String::new(),
    };

    let made = beside_another_writer(&db, profiles.create(request)).await;

    assert_eq!(made.display_name, "Liz");
}
