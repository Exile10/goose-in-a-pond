//! A guest's phone, and one linked to nobody in a home of several, is shown no camera, none of the
//! household's notices and no activity, and its chat turns are sent as a visitor's. A role that
//! changes, or a phone linked later, counts at once.

#[path = "support/household.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::StreamExt;
use pond_api::routes::answer_cut_turns;
use pond_core::mcp::domain::notice_delivery::Wake;
use pond_core::mcp::ports::notification::{Notification, NotificationSender};
use pond_core::mcp::ports::notification_relay::NotificationRelay;
use pond_core::models::domain::message::ChatMessage;
use pond_core::models::ports::agent::Agent;
use pond_core::models::ports::voice_match::{
    HeardTake, TakeError, VoiceMatchEngine, VoiceModelState, VoiceModelStatus,
};
use pond_core::shared::mocks::mock_agent::MockAgent;
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::domain::sensor::CameraEvent;
use pond_core::user_data::domain::session::{
    IdentificationSource, SessionIdentity, SessionMessage, SessionSurface,
};
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_infra::broadcast_notification_sender::BroadcastNotificationSender;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use pond_infra::sqlite_notification_history::SqliteNotificationHistory;
use pond_infra::sqlite_notification_queue::SqliteNotificationQueue;
use pond_infra::sqlite_notification_recipients::SqliteNotificationRecipients;
use serde_json::{json, Value};
use support::{household, household_with, Household, ADA, JERRY, LIZ, TABLET};
use tower::ServiceExt;

/// Every read that shows the home, an unknown camera or event included: a refusal comes first.
const SHOWS_THE_HOME: [&str; 15] = [
    "/api/v1/activity",
    "/api/v1/activity/summary",
    "/api/v1/camera/events?camera_id=front",
    "/api/v1/camera/events/1/snapshot",
    "/api/v1/camera/snapshot",
    "/api/v1/camera/stream",
    "/api/v1/camera/front/snapshot",
    "/api/v1/camera/front/stream",
    "/api/v1/cameras",
    "/api/v1/faces",
    "/api/v1/schedules/events",
    "/api/v1/sensors/hall",
    "/api/v1/vision/config",
    "/api/v1/vision/events/stream",
    "/api/v1/vision/status",
];

/// The answer's head only, since a stream's body never ends.
async fn open(home: &Household, uri: &str, token: &str) -> axum::response::Response {
    let request = Request::builder()
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    home.router.clone().oneshot(request).await.unwrap()
}

async fn device_of(home: &Household, token: &str) -> String {
    let (status, me) = home
        .send(Method::GET, "/api/v1/devices/self", token, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    me["device_id"].as_str().unwrap().to_string()
}

async fn set_role(home: &Household, member: &str, role: Role) {
    let profiles = &home.state.profile_repo;
    profiles.set_role(member, role, None).await.unwrap();
}

async fn link(home: &Household, token: &str, member: Option<&str>) {
    let device = device_of(home, token).await;
    SqliteDeviceAttribution::new(home.state.db.system.clone())
        .set_device_profile(&device, member)
        .await
        .unwrap();
}

/// Leaves Jerry living alone.
async fn only_jerry_stays(home: &Household) {
    for member in [&home.liz, &home.ada] {
        let uri = format!("/api/v1/profiles/{member}");
        let (status, body) = home.send(Method::DELETE, &uri, JERRY, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn only_those_who_live_here_see_the_cameras_and_the_activity() {
    let home = household().await;
    for uri in SHOWS_THE_HOME {
        for token in [ADA, TABLET] {
            let (status, answer) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {uri}: {answer}");
            assert_eq!(
                answer,
                json!({
                    "error": "only a member of this household may see this",
                    "who_can_grant": "owner",
                    "owners": ["Jerry"],
                }),
                "{token} {uri}"
            );
        }
        for token in [JERRY, LIZ] {
            let status = open(&home, uri, token).await.status();
            assert_ne!(status, StatusCode::FORBIDDEN, "{token} {uri}");
        }
    }

    let seen = CameraEvent {
        id: None,
        camera_id: "front".into(),
        event_type: "person".into(),
        confidence: Some(0.9),
        snapshot_path: None,
        metadata: Some(json!({"name": "Jerry"}).to_string()),
        acknowledged: false,
        created_at: chrono::Utc::now(),
    };
    let id = home.state.camera_storage.record_event(seen).await.unwrap();
    let uri = format!("/api/v1/camera/events/{id}/acknowledge");
    for token in [ADA, TABLET] {
        let (status, _) = home.send(Method::PATCH, &uri, token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
    }
    let events = "/api/v1/camera/events?camera_id=front";
    let (status, body) = home.send(Method::GET, events, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"][0]["metadata"]["name"], "Jerry");
    assert_eq!(body["events"][0]["acknowledged"], false);
}

#[tokio::test]
async fn a_changed_role_or_a_link_made_later_counts_at_once() {
    let home = household().await;
    let sees = |token: &'static str| {
        let home = &home;
        async move { open(home, "/api/v1/cameras", token).await.status() }
    };
    assert_eq!(sees(ADA).await, StatusCode::FORBIDDEN);
    set_role(&home, &home.ada, Role::Member).await;
    assert_eq!(sees(ADA).await, StatusCode::OK);

    assert_eq!(sees(LIZ).await, StatusCode::OK);
    set_role(&home, &home.liz, Role::Guest).await;
    assert_eq!(sees(LIZ).await, StatusCode::FORBIDDEN);

    assert_eq!(sees(TABLET).await, StatusCode::FORBIDDEN);
    link(&home, TABLET, Some(&home.jerry)).await;
    assert_eq!(sees(TABLET).await, StatusCode::OK);
}

#[tokio::test]
async fn in_a_home_of_one_a_phone_linked_to_nobody_is_that_person() {
    let home = household().await;
    only_jerry_stays(&home).await;
    for uri in ["/api/v1/cameras", "/api/v1/vision/status"] {
        let (status, body) = home.send(Method::GET, uri, TABLET, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    }
}

#[tokio::test]
async fn an_open_stream_ends_when_its_caller_no_longer_lives_here() {
    let home = household().await;
    let answer = open(&home, "/api/v1/schedules/events", LIZ).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let mut stream = answer.into_body().into_data_stream();
    let short = Duration::from_millis(100);
    assert!(
        tokio::time::timeout(short, stream.next()).await.is_err(),
        "nothing has happened yet, and the stream stays open"
    );

    set_role(&home, &home.liz, Role::Guest).await;
    let ended = async { while stream.next().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(20), ended)
        .await
        .expect("the stream was left open for a guest");
}

/// A read that fails is not a refusal, and not an answer either.
#[tokio::test]
async fn a_caller_the_pond_cannot_place_is_told_to_ask_again() {
    let (home, _) = household_with_notices().await;
    sqlx::query("ALTER TABLE profiles RENAME TO unreadable")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    for uri in [
        "/api/v1/cameras",
        "/api/v1/activity",
        "/api/v1/notifications/pending",
        "/api/v1/notifications/history",
    ] {
        let (status, body) = home.send(Method::GET, uri, LIZ, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {body}");
        assert!(body["error"].as_str().unwrap().contains("try again"));
    }
}

/// A camera or a sensor followed as personal context would file what the home sees under a guest.
#[tokio::test]
async fn a_guest_follows_no_camera_or_sensor_and_loses_one_they_had() {
    let home = household().await;
    let follow = |token: &'static str, kind: &'static str| {
        let home = &home;
        async move {
            let ask = json!({"kind": kind, "provider": "hall", "session_id": "s"});
            home.send(Method::POST, "/api/v1/context/sources", token, Some(ask))
                .await
        }
    };
    for kind in ["camera", "sensor"] {
        let (status, body) = follow(ADA, kind).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{kind}: {body}");
        assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
        let (status, body) = follow(LIZ, kind).await;
        assert_eq!(status, StatusCode::OK, "{kind}: {body}");
    }

    sqlx::query(
        "INSERT INTO context_items (id, source_id, external_id, profile_id, source_kind, \
         item_kind, occurred_at, ingested_at, title, body, participants, sensitivity) VALUES \
         ('i', 'camera:hall', 'e', ?, 'camera', 'message', '2026-12-24T07:00:00Z', \
          '2026-12-24T07:00:00Z', 'person at hall', '', '[]', 'sensitive')",
    )
    .bind(&home.liz)
    .execute(&home.state.db.system)
    .await
    .unwrap();
    for (role, shown) in [(Role::Member, 1), (Role::Guest, 0), (Role::Member, 1)] {
        set_role(&home, &home.liz, role).await;
        for uri in [
            "/api/v1/context/items?session_id=s",
            "/api/v1/context/items?session_id=s&q=person",
        ] {
            let (status, body) = home.send(Method::GET, uri, LIZ, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let items = body["items"].as_array().unwrap();
            assert_eq!(items.len(), shown, "{role:?} {uri}: {body}");
        }
    }
}

/// A to-do that waits for a camera would push to its owner's phone what the camera saw.
#[tokio::test]
async fn a_guest_hangs_no_todo_on_a_camera_or_a_sensor() {
    let home = household().await;
    let kinds = |token: &'static str| {
        let home = &home;
        async move {
            let uri = "/api/v1/me/hooks/sources";
            let (status, body) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token}: {body}");
            let sources = body["sources"].as_array().unwrap();
            let mut kinds: Vec<String> = sources
                .iter()
                .map(|source| source["kind"].as_str().unwrap().to_string())
                .collect();
            kinds.dedup();
            kinds
        }
    };
    assert_eq!(kinds(LIZ).await, ["presence", "camera"]);
    assert_eq!(kinds(ADA).await, ["presence"]);

    let waits_for = |source: &str, event: &str| {
        let spec = json!({"source_id": source, "event": event});
        json!({"text": format!("wait for {source}"), "hooks": [{"kind": "event", "spec": spec}]})
    };
    let todos = "/api/v1/me/todos";
    // One the pond does not list is refused the same way: a hook may name a camera that is off.
    for (source, event) in [
        ("camera:front", "person"),
        ("camera:unlisted", "motion"),
        ("sensor:hall", "motion"),
    ] {
        let ask = waits_for(source, event);
        let (status, body) = home.send(Method::POST, todos, ADA, Some(ask.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{source}: {body}");
        assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
        let (status, body) = home.send(Method::POST, todos, LIZ, Some(ask)).await;
        assert_eq!(status, StatusCode::CREATED, "{source}: {body}");
    }

    let own = waits_for("presence:home", "arrive");
    let (status, kept) = home.send(Method::POST, todos, ADA, Some(own)).await;
    assert_eq!(status, StatusCode::CREATED, "{kept}");
    let edit = format!("{todos}/{}", kept["id"].as_str().unwrap());
    let ask = waits_for("camera:front", "person");
    let (status, body) = home.send(Method::PATCH, &edit, ADA, Some(ask)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (_, body) = home.send(Method::GET, todos, ADA, None).await;
    assert_eq!(body["todos"][0]["hooks"], kept["hooks"], "left as it was");
}

/// The phone sends every hook back with an edit, so one from their time as a member comes with it.
#[tokio::test]
async fn a_member_made_a_guest_still_edits_a_todo_that_waited_for_a_camera() {
    let home = household().await;
    let on = |source: &str| {
        let spec = json!({"source_id": source, "event": "person"});
        json!({"kind": "event", "spec": spec})
    };
    let todos = "/api/v1/me/todos";
    let ask = json!({"text": "call the garage", "hooks": [on("camera:front")]});
    let (status, held) = home.send(Method::POST, todos, LIZ, Some(ask)).await;
    assert_eq!(status, StatusCode::CREATED, "{held}");
    let edit = format!("{todos}/{}", held["id"].as_str().unwrap());

    set_role(&home, &home.liz, Role::Guest).await;
    let ask = json!({"text": "call the garage today", "hooks": [on("camera:front")]});
    let (status, body) = home.send(Method::PATCH, &edit, LIZ, Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["text"], "call the garage today");

    let both = json!([on("camera:front"), on("camera:back")]);
    let ask = json!({"text": "watch the back too", "hooks": both});
    let (status, body) = home.send(Method::PATCH, &edit, LIZ, Some(ask)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (_, body) = home.send(Method::GET, todos, LIZ, None).await;
    assert_eq!(body["todos"][0]["text"], "call the garage today", "{body}");
}

/// The app greets by `user_name` when it knows no member, so for these phones there is none.
#[tokio::test]
async fn the_main_members_name_is_not_in_a_visitors_settings() {
    let home = household().await;
    let settings = &home.state.settings_repo;
    settings.set_key("user_name", "Jerry".into()).await.unwrap();
    for (token, name) in [(JERRY, "Jerry"), (LIZ, "Jerry"), (ADA, ""), (TABLET, "")] {
        let (status, body) = home
            .send(Method::GET, "/api/v1/settings", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["user_name"], name, "{token}");
    }
}

/// Enrolled faces and voices say who lives here. A guest is told of their own and nobody else's.
#[tokio::test]
async fn a_guest_reads_their_own_enrolment_and_no_other_members() {
    struct Ready;
    #[async_trait]
    impl VoiceMatchEngine for Ready {
        fn model_status(&self) -> VoiceModelStatus {
            VoiceModelStatus {
                state: VoiceModelState::Ready,
                progress: None,
            }
        }
        fn model_name(&self) -> &str {
            "test-model"
        }
        fn fetch_model(&self) {}
        async fn hear_take(&self, _: Vec<f32>, _: bool) -> Result<HeardTake, TakeError> {
            unreachable!("nobody enrols here")
        }
    }
    let home = household_with(|state| state.voice_match = Some(Arc::new(Ready))).await;

    for (token, named) in [
        (JERRY, vec!["Ada", "Jerry", "Liz"]),
        (LIZ, vec!["Ada", "Jerry", "Liz"]),
        (ADA, vec!["Ada"]),
        (TABLET, vec![]),
    ] {
        let uri = "/api/v1/voice/prints";
        let (status, body) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
        let members = body["members"].as_array().unwrap();
        let mut names: Vec<&str> = members
            .iter()
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, named, "{token}");
    }

    // This pond has no face engine, so a caller who is let past the check is told that instead.
    for suffix in ["", "/threshold"] {
        for (token, whose, refused) in [
            (LIZ, &home.jerry, false),
            (ADA, &home.ada, false),
            (ADA, &home.jerry, true),
            (TABLET, &home.jerry, true),
        ] {
            let uri = format!("/api/v1/faces/profile/{whose}{suffix}");
            let (status, body) = home.send(Method::GET, &uri, token, None).await;
            let want = match refused {
                true => StatusCode::FORBIDDEN,
                false => StatusCode::SERVICE_UNAVAILABLE,
            };
            assert_eq!(status, want, "{token} {uri}: {body}");
        }
    }
}

// Notices

#[derive(Default)]
struct Wakes(Mutex<Vec<(String, String)>>);

#[async_trait]
impl NotificationRelay for Wakes {
    async fn relay(&self, notice: &Notification) -> anyhow::Result<Wake> {
        let woken = (notice.target.clone(), notice.title.clone());
        self.0.lock().unwrap().push(woken);
        Ok(Wake::Sent)
    }
}

struct Notices {
    sender: Arc<BroadcastNotificationSender>,
    wakes: Arc<Wakes>,
}

/// The household with its notices wired as `main.rs` wires them, and each phone's pairing live.
async fn household_with_notices() -> (Household, Notices) {
    let mut notices = None;
    let home = household_with(|state| {
        let pool = state.db.system.clone();
        let queue = Arc::new(SqliteNotificationQueue::new(pool.clone()));
        let history = Arc::new(SqliteNotificationHistory::new(pool.clone()));
        let (tx, _) = tokio::sync::broadcast::channel::<Notification>(64);
        let wakes = Arc::new(Wakes::default());
        let sender = Arc::new(
            BroadcastNotificationSender::new(tx.clone(), queue.clone(), Some(wakes.clone()))
                .with_household_recipients(Arc::new(SqliteNotificationRecipients::new(
                    pool.clone(),
                )))
                .with_device_attribution(Arc::new(SqliteDeviceAttribution::new(pool)))
                .with_history(history.clone()),
        );
        state.notification_tx = tx;
        state.notification_queue = Some(queue);
        state.notification_history = Some(history);
        state.notification_sender = Some(sender.clone());
        notices = Some(Notices { sender, wakes });
    })
    .await;
    for token in [JERRY, LIZ, ADA, TABLET] {
        let device = device_of(&home, token).await;
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, refresh_hash, device_id, client_id, \
             client_type, created_at, expires_at, refresh_expires_at, last_seen_at) \
             VALUES (?, ?, ?, ?, 'gotg', '', '', '', '')",
        )
        .bind(token)
        .bind(format!("refresh-{token}"))
        .bind(&device)
        .bind(&device)
        .execute(&home.state.db.system)
        .await
        .unwrap();
    }
    (home, notices.expect("the state was adjusted"))
}

fn notice(id: &str, title: &str) -> Notification {
    Notification {
        id: id.into(),
        target: "broadcast".into(),
        category: "alert".into(),
        title: title.into(),
        body: "body".into(),
        timestamp: "2026-12-24T07:00:00Z".into(),
        data: None,
    }
}

async fn titles(home: &Household, list: &str, token: &str) -> Vec<String> {
    let uri = format!("/api/v1/notifications/{list}");
    let (status, body) = home.send(Method::GET, &uri, token, None).await;
    assert_eq!(status, StatusCode::OK, "{token} {list}: {body}");
    let mut titles: Vec<String> = body["notifications"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|n| n["title"].as_str().unwrap().to_string())
        .collect();
    titles.sort();
    titles
}

#[tokio::test]
async fn a_visitor_is_woken_for_and_shown_only_their_own_notices() {
    let (home, notices) = household_with_notices().await;
    let brief = notice("brief", "Jerry's Daily Brief");
    notices.sender.broadcast(brief).await.unwrap();
    let hers = notice("reminder", "Take your tablets");
    notices.sender.send_to_profile(&home.ada, hers).await;
    let mut reply = notice("reply", "Goose answered");
    reply.target = device_of(&home, TABLET).await;
    notices.sender.send(reply).await.unwrap();

    for (token, own) in [(ADA, "Take your tablets"), (TABLET, "Goose answered")] {
        assert_eq!(titles(&home, "pending", token).await, [own], "{token}");
        assert_eq!(titles(&home, "history", token).await, [own], "{token}");
        let device = device_of(&home, token).await;
        let woken = notices.wakes.0.lock().unwrap().clone();
        let woken: Vec<_> = woken.iter().filter(|(to, _)| *to == device).collect();
        assert_eq!(woken, [&(device.clone(), own.to_string())], "{token}");
    }
    for token in [JERRY, LIZ] {
        for list in ["pending", "history"] {
            let read = titles(&home, list, token).await;
            assert_eq!(read, ["Jerry's Daily Brief"], "{token} {list}");
        }
    }

    // What they cannot read they cannot mark either, so the unread count says nothing of it.
    let ids = Some(json!({"ids": ["brief", "reminder"]}));
    let uri = "/api/v1/notifications/history/read";
    let (status, body) = home.send(Method::POST, uri, ADA, ids).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["marked"], 1);
}

/// Rows from when they were a member, or from before this rule, stay stored; only reading differs.
#[tokio::test]
async fn notices_already_stored_for_a_phone_follow_who_it_is_now() {
    let (home, notices) = household_with_notices().await;
    let alert = notice("unlocked", "My Pond unlocked");
    notices.sender.broadcast(alert).await.unwrap();
    for list in ["pending", "history"] {
        assert_eq!(titles(&home, list, LIZ).await, ["My Pond unlocked"]);
    }

    set_role(&home, &home.liz, Role::Guest).await;
    for list in ["pending", "history"] {
        assert!(titles(&home, list, LIZ).await.is_empty(), "{list}");
    }

    set_role(&home, &home.liz, Role::Member).await;
    link(&home, TABLET, Some(&home.liz)).await;
    for token in [LIZ, TABLET] {
        assert_eq!(titles(&home, "history", token).await, ["My Pond unlocked"]);
    }
}

/// Reads `stream` until `wanted` arrives; everything that came by then.
async fn heard_until(
    stream: &mut (impl futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
    wanted: &str,
) -> String {
    let mut heard = String::new();
    while !heard.contains(wanted) {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
        let Ok(Some(Ok(bytes))) = chunk else {
            panic!("{wanted} never came: {heard}");
        };
        heard.push_str(&String::from_utf8_lossy(&bytes));
    }
    heard
}

#[tokio::test]
async fn a_visitors_open_stream_carries_only_their_own_notices() {
    let (home, notices) = household_with_notices().await;
    let device = device_of(&home, ADA).await;
    let uri = format!("/api/v1/notifications/stream?device_id={device}");
    let answer = open(&home, &uri, ADA).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let mut stream = answer.into_body().into_data_stream();
    // Read past the queue first, so what follows comes to it live.
    let quiet = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
    assert!(quiet.is_err(), "nothing was waiting for her");

    let sender = &notices.sender;
    sender
        .broadcast(notice("brief", "Daily Brief"))
        .await
        .unwrap();
    let status = notice("warming", "The Pond is warming up");
    sender.publish_live(status).await.unwrap();
    let hers = notice("reminder", "Take your tablets");
    sender.send_to_profile(&home.ada, hers).await;
    let heard = heard_until(&mut stream, "Take your tablets").await;
    assert!(!heard.contains("Daily Brief"), "{heard}");
    assert!(!heard.contains("warming up"), "{heard}");

    // The same open stream, once she lives here.
    set_role(&home, &home.ada, Role::Member).await;
    sender
        .broadcast(notice("bins", "Bins go out"))
        .await
        .unwrap();
    heard_until(&mut stream, "Bins go out").await;
}

// Chat

async fn household_and_agent() -> (Household, Arc<MockAgent>) {
    let agent = Arc::new(MockAgent::new());
    let engine: Arc<dyn Agent> = agent.clone();
    (household_with(|state| state.agent = engine).await, agent)
}

const CHAT_ROUTES: [&str; 3] = [
    "/api/v1/chat",
    "/api/v1/chat/stream",
    "/api/v1/agent/chat/stream",
];

/// Whether the turn `token` sends reaches the engine as a visitor's.
async fn sent_as_visitor(
    home: &Household,
    agent: &MockAgent,
    uri: &str,
    token: &str,
    body: Value,
) -> bool {
    let (status, answer) = home.send(Method::POST, uri, token, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{token} {uri}: {answer}");
    let sent = agent.last_request().expect("the turn reached the engine");
    sent.from_visitor
}

#[tokio::test]
async fn a_visitors_chat_turn_is_sent_as_one_on_every_route() {
    let (home, agent) = household_and_agent().await;
    for uri in CHAT_ROUTES {
        for (token, visitor) in [(JERRY, false), (LIZ, false), (ADA, true), (TABLET, true)] {
            let ask = json!({"message": "who am I?"});
            let sent = sent_as_visitor(&home, &agent, uri, token, ask).await;
            assert_eq!(sent, visitor, "{token} {uri}");
            // A locked phone is held as nobody's, and is still its member's phone.
            let ask = json!({"message": "who am I?", "device_locked": true});
            let sent = sent_as_visitor(&home, &agent, uri, token, ask).await;
            assert_eq!(sent, visitor, "locked {token} {uri}");
        }
        // The body cannot say otherwise.
        let ask = json!({"message": "hi", "from_visitor": false, "sent_by_member": true});
        assert!(sent_as_visitor(&home, &agent, uri, ADA, ask).await, "{uri}");
    }

    only_jerry_stays(&home).await;
    for uri in CHAT_ROUTES {
        let ask = json!({"message": "who am I?"});
        let sent = sent_as_visitor(&home, &agent, uri, TABLET, ask).await;
        assert!(!sent, "in a home of one it is that person's: {uri}");
    }
}

/// The pond answers these itself after a restart, with no caller left to ask.
#[tokio::test]
async fn a_cut_turn_is_answered_as_a_visitors_when_a_visitor_asked_it() {
    for (token, member, alone, visitor) in [
        (Some(ADA), true, false, true),
        (Some(TABLET), false, false, true),
        (Some(LIZ), true, false, false),
        // Said at the pond itself, which no phone sent.
        (None, false, false, false),
        // In a home of one, a phone linked to nobody is that person's.
        (Some(TABLET), false, true, false),
    ] {
        let (home, agent) = household_and_agent().await;
        if alone {
            only_jerry_stays(&home).await;
        }
        let sessions = home.state.session_storage.clone();
        sessions.create_session("cut".into()).await.unwrap();
        let device = match token {
            Some(token) => Some(device_of(&home, token).await),
            None => None,
        };
        let surface = match device {
            Some(_) => SessionSurface::Phone,
            None => SessionSurface::Pond,
        };
        sessions
            .mark_surface("cut", surface, device.as_deref())
            .await
            .unwrap();
        if member {
            let asked_by = match token {
                Some(ADA) => &home.ada,
                _ => &home.liz,
            };
            let identity = SessionIdentity {
                profile_id: Some(asked_by.clone()),
                source: IdentificationSource::PairedDevice,
                confidence: None,
            };
            sessions
                .set_session_identity("cut", &identity)
                .await
                .unwrap();
        }
        let asked = ChatMessage::user("What did the camera see?");
        let asked = SessionMessage::new("c1".into(), "cut".into(), asked);
        sessions.add_message("cut".into(), asked).await.unwrap();

        let since = chrono::Utc::now() - chrono::Duration::minutes(60);
        assert_eq!(answer_cut_turns(home.state.clone(), since).await, 1);
        let sent = agent.last_request().expect("the turn was answered");
        assert_eq!(sent.from_visitor, visitor, "{token:?} alone: {alone}");
        if !member {
            assert_eq!(sent.profile_scope, ProfileScope::Guest, "{token:?}");
        }
    }
}
