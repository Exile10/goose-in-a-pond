//! A guest's phone, and one linked to nobody in a home of several, is shown no camera, none of the
//! household's notices, no activity and none of what the household wrote for Goose, and its chat
//! turns are sent as a visitor's. A role that changes, or a phone linked later, counts at once.

#[path = "support/household.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::StreamExt;
use pond_api::routes::answer_cut_turns;
use pond_core::mcp::domain::notice_delivery::{
    marked, morning_notice, HeldNotice, Wake, LEADS_MORNING_KEY,
};
use pond_core::mcp::ports::notification::{Notification, NotificationSender, OpenScreen};
use pond_core::mcp::ports::notification_relay::NotificationRelay;
use pond_core::models::domain::message::ChatMessage;
use pond_core::models::ports::agent::Agent;
use pond_core::models::ports::voice_match::{
    HeardTake, TakeError, VoiceMatchEngine, VoiceModelState, VoiceModelStatus,
};
use pond_core::prompts::builtin_template_content;
use pond_core::shared::domain::agent_note::{AgentNote, NoteKind};
use pond_core::shared::domain::long_task::{LongTask, LongTaskBudget};
use pond_core::shared::mocks::mock_agent::MockAgent;
use pond_core::shared::ports::agent_notes::AgentNotesRepository;
use pond_core::shared::ports::long_task::LongTaskRepository;
use pond_core::user_data::domain::phone_presence::PhoneLink;
use pond_core::user_data::domain::profile::{ProfileScope, Role};
use pond_core::user_data::domain::prompt_extra::PromptExtra;
use pond_core::user_data::domain::prompt_template::{PromptTemplate, FACTORY_VERSION};
use pond_core::user_data::domain::recipe::AgentRecipe;
use pond_core::user_data::domain::sensor::CameraEvent;
use pond_core::user_data::domain::session::{
    IdentificationSource, SessionIdentity, SessionMessage, SessionSurface,
};
use pond_core::user_data::domain::skill::UserSkill;
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::device_registry::RegisterDeviceRequest;
use pond_core::user_data::ports::phone_presence::PhoneLinks;
use pond_infra::broadcast_notification_sender::BroadcastNotificationSender;
use pond_infra::sqlite_agent_notes::SqliteAgentNotes;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use pond_infra::sqlite_long_task::SqliteLongTaskRepository;
use pond_infra::sqlite_notification_history::SqliteNotificationHistory;
use pond_infra::sqlite_notification_queue::SqliteNotificationQueue;
use pond_infra::sqlite_notification_recipients::SqliteNotificationRecipients;
use pond_infra::sqlite_phone_presence::SqlitePhoneLinks;
use pond_infra::sqlite_prompt_extra::SqlitePromptExtraRepository;
use pond_infra::sqlite_prompt_template::SqlitePromptTemplateRepository;
use pond_infra::sqlite_recipe::SqliteRecipeRepository;
use pond_infra::sqlite_skill::SqliteSkillRepository;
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

/// The token plays from the household's own account, and a paired phone, a headset included, is named
/// after its owner. What a member is answered of them depends on the host's Bluetooth and sound.
#[tokio::test]
async fn a_visitor_gets_no_account_token_and_no_list_of_the_homes_phones() {
    let home = household().await;
    let accounts = [
        "/api/v1/player/user-token?service=spotify",
        "/api/v1/player/user-token?service=spotify&refresh=true",
        "/api/v1/connections/bluetooth/devices",
        "/api/v1/audio/devices",
    ];
    for uri in accounts {
        for token in [ADA, TABLET] {
            let (status, answer) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {uri}: {answer}");
            assert_eq!(answer["owners"], json!(["Jerry"]), "{token} {uri}");
        }
    }
    let test = "/api/v1/audio/devices/test";
    for token in [ADA, TABLET] {
        let (status, answer) = home.send(Method::POST, test, token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {answer}");
    }
    for token in [JERRY, LIZ] {
        for uri in [accounts[0], "/api/v1/audio/devices"] {
            let status = open(&home, uri, token).await.status();
            assert_ne!(status, StatusCode::FORBIDDEN, "{token} {uri}");
        }
        let (status, _) = home.send(Method::POST, test, token, None).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{token}");
    }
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

/// A phone is linked by a name its caller sends, so a guest could follow whose name they send. The
/// refusal comes before the pond's Bluetooth is asked, which a test machine may not have.
#[tokio::test]
async fn a_guest_links_no_phone_and_is_not_told_who_is_home() {
    const PRESENCE: &str = "/api/v1/presence/phone";
    let home = household().await;
    let links = SqlitePhoneLinks::new(home.state.db.system.clone());
    let link = PhoneLink {
        device_id: device_of(&home, LIZ).await,
        profile_id: home.liz.clone(),
        bluetooth_address: "AA:BB:CC:00:04:EC".into(),
        bluetooth_name: "Liz's phone".into(),
        linked_at: chrono::Utc::now(),
    };
    links.link(&link).await.unwrap();
    let (status, body) = home.send(Method::GET, PRESENCE, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["linked"], true, "{body}");

    set_role(&home, &home.liz, Role::Guest).await;
    for token in [ADA, LIZ] {
        let name = json!({"device_name": "Jerry's phone"});
        for (method, sent) in [(Method::GET, None), (Method::POST, Some(name))] {
            let (status, body) = home.send(method, PRESENCE, token, sent).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {body}");
            assert_eq!(body, json!({"error": "presence_members_only"}), "{token}");
        }
    }

    // What they linked as a member is still theirs to remove.
    let (status, body) = home.send(Method::DELETE, PRESENCE, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(links.links().await.unwrap().is_empty());
}

/// A read that fails is not a refusal, and not an answer either.
#[tokio::test]
async fn a_caller_the_pond_cannot_place_is_told_to_ask_again() {
    let (home, _) = household_with_notices().await;
    let own = "/api/v1/devices/self";
    let (status, body) = home.send(Method::GET, own, TABLET, None).await;
    assert_eq!((status, &body["role"]), (StatusCode::OK, &json!(null)));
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
    // No role would read as a visitor's, and the screen would drop what its member has open.
    let (status, body) = home.send(Method::GET, own, TABLET, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let uri = "/api/v1/presence/phone";
    let (status, body) = home.send(Method::GET, uri, LIZ, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "role_unavailable");
}

/// A lock beside everybody's phones, all in one room; answers the room and the lock.
async fn a_room_with_a_lock_and_the_phones(home: &Household) -> (String, String) {
    let kitchen = Some(json!({"name": "Kitchen"}));
    let (status, room) = home
        .send(Method::POST, "/api/v1/rooms", JERRY, kitchen)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{room}");
    let room = room["id"].as_str().unwrap().to_string();
    let lock = RegisterDeviceRequest {
        id: None,
        name: "Front door".into(),
        device_type: "lock".into(),
        hostname: None,
        capabilities: vec![],
        room_id: None,
    };
    let lock = home.state.device_registry.register(lock).await.unwrap().id;
    sqlx::query("UPDATE devices SET room_id = ?")
        .bind(&room)
        .execute(&home.state.db.system)
        .await
        .unwrap();
    (room, lock)
}

/// When a member's phone was last here tells when they are about.
#[tokio::test]
async fn a_visitor_is_not_shown_members_phones_or_when_they_were_online() {
    let home = household().await;
    let (room, lock) = a_room_with_a_lock_and_the_phones(&home).await;
    for uri in [
        "/api/v1/devices".to_string(),
        format!("/api/v1/rooms/{room}/devices"),
    ] {
        for (token, all) in [(ADA, false), (TABLET, false), (LIZ, true), (JERRY, true)] {
            let (status, body) = home.send(Method::GET, &uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token} {uri}: {body}");
            let mut shown: Vec<String> = body["devices"]
                .as_array()
                .expect("a list")
                .iter()
                .map(|d| d["id"].as_str().unwrap().to_string())
                .collect();
            shown.sort();
            let mut wanted = vec![lock.clone(), device_of(&home, token).await];
            if all {
                wanted = vec![lock.clone()];
                for phone in [JERRY, LIZ, ADA, TABLET] {
                    wanted.push(device_of(&home, phone).await);
                }
            }
            wanted.sort();
            assert_eq!(shown, wanted, "{token} {uri}");
            for row in body["devices"].as_array().unwrap() {
                assert!(row["last_seen"].is_string(), "{row}");
                assert!(row["registered_at"].is_string(), "{row}");
            }
        }
    }
}

#[tokio::test]
async fn a_visitor_cannot_refresh_or_retire_anothers_phone() {
    let home = household().await;
    let (_, lock) = a_room_with_a_lock_and_the_phones(&home).await;
    let lizs = device_of(&home, LIZ).await;
    for token in [ADA, TABLET] {
        let own = device_of(&home, token).await;
        for report in ["offline", "heartbeat"] {
            let uri = format!("/api/v1/devices/{lizs}/{report}");
            let (status, body) = home.send(Method::POST, &uri, token, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {report}: {body}");
            assert_eq!(body["error"], "device_not_yours", "{token} {report}");
            for id in [&own, &lock] {
                let uri = format!("/api/v1/devices/{id}/{report}");
                let (status, body) = home.send(Method::POST, &uri, token, None).await;
                assert_eq!(status, StatusCode::OK, "{token} {report}: {body}");
            }
        }
    }
    let read = home.state.device_registry.get_device(&lizs).await.unwrap();
    assert!(read.unwrap().is_online, "a visitor marked it offline");

    let uri = format!("/api/v1/devices/{lizs}/offline");
    let (status, body) = home.send(Method::POST, &uri, JERRY, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A phone's own heartbeat asks nothing about its member, so a failed read never stops it.
#[tokio::test]
async fn a_phones_own_heartbeat_needs_no_role() {
    let home = household().await;
    let (own, other) = (device_of(&home, LIZ).await, device_of(&home, JERRY).await);
    sqlx::query("ALTER TABLE profiles RENAME TO unreadable")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    for (id, wanted) in [
        (own, StatusCode::OK),
        (other, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let uri = format!("/api/v1/devices/{id}/heartbeat");
        let (status, body) = home.send(Method::POST, &uri, LIZ, None).await;
        assert_eq!(status, wanted, "{body}");
    }
    let (status, body) = home.send(Method::GET, "/api/v1/devices", LIZ, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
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

const WRITTEN: [(&str, &str); 10] = [
    ("user_name", "Jerry"),
    ("assistant_personality", "Dry, like Jerry"),
    ("prompt_addendum", "Liz is on nights"),
    ("custom_system_prompt", "You serve this family"),
    ("vision_camera_url", "rtsp://10.0.0.9/live"),
    ("vision_audio_url", "rtsp://10.0.0.9/sound"),
    (
        "vision_extra_cameras",
        r#"[{"id":"gate","url":"rtsp://10.0.0.8/live"}]"#,
    ),
    ("vision_removed_cameras", r#"["/dev/v4l/by-id/usb-gate"]"#),
    ("weather_latitude", "-1.2921"),
    ("weather_longitude", "36.8219"),
];

/// Whether the settings `body` hold what the household wrote and where it is: all of it or none.
fn tells_all(body: &Value) -> bool {
    let whole = body["user_name"] == "Jerry"
        && body["assistant_personality"] == "Dry, like Jerry"
        && body["prompt_addendum"] == "Liz is on nights"
        && body["custom_system_prompt"] == "You serve this family"
        && body["vision_camera_url"] == "rtsp://10.0.0.9/live"
        && body["vision_audio_url"] == "rtsp://10.0.0.9/sound"
        && body["vision_extra_cameras"][0]["url"] == "rtsp://10.0.0.8/live"
        && body["vision_removed_cameras"][0] == "/dev/v4l/by-id/usb-gate"
        && body["weather_latitude"] == -1.2921
        && body["weather_longitude"] == 36.8219;
    let blank = body["user_name"] == ""
        && body["assistant_personality"] == ""
        && body["prompt_addendum"] == ""
        && body["custom_system_prompt"].is_null()
        && body["vision_camera_url"] == ""
        && body["vision_audio_url"] == ""
        && body["vision_extra_cameras"] == json!([])
        && body["vision_removed_cameras"] == json!([])
        && body["weather_latitude"] == 0.0
        && body["weather_longitude"] == 0.0;
    assert!(whole || blank, "half of it: {body}");
    whole
}

async fn household_with_written_settings() -> Household {
    let home = household().await;
    for (key, value) in WRITTEN {
        let settings = &home.state.settings_repo;
        settings.set_key(key, value.into()).await.unwrap();
    }
    home
}

#[tokio::test]
async fn a_visitors_settings_hold_nothing_the_household_wrote_and_not_where_it_is() {
    let home = household_with_written_settings().await;
    let read = |token: &'static str| {
        let home = &home;
        async move {
            let uri = "/api/v1/settings";
            let (status, body) = home.send(Method::GET, uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token}: {body}");
            body
        }
    };
    for (token, told) in [(JERRY, true), (LIZ, true), (ADA, false), (TABLET, false)] {
        assert_eq!(tells_all(&read(token).await), told, "{token}");
    }

    // The pond's own screen, which is linked to nobody and is the main member's.
    let mut request = Request::builder()
        .uri("/api/v1/settings")
        .header("Authorization", format!("Bearer {TABLET}"))
        .body(Body::empty())
        .unwrap();
    let here = std::net::SocketAddr::from(([127, 0, 0, 1], 40_000));
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(here));
    let answer = home.router.clone().oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(tells_all(&serde_json::from_slice(&bytes).unwrap()));

    only_jerry_stays(&home).await;
    assert!(tells_all(&read(TABLET).await), "a home of one");
}

/// A client may send the whole page back, with every blank it was shown.
#[tokio::test]
async fn a_visitor_writes_none_of_the_blanks_they_were_shown_over_what_is_stored() {
    let home = household_with_written_settings().await;
    for token in [ADA, TABLET] {
        let uri = "/api/v1/settings";
        let (_, shown) = home.send(Method::GET, uri, token, None).await;
        assert!(!tells_all(&shown), "{token}");
        for blanks in [
            shown,
            json!({"custom_system_prompt": null, "prompt_addendum": ""}),
        ] {
            let (status, body) = home.send(Method::PUT, uri, token, Some(blanks)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {body}");
        }
    }
    let stored = home.state.settings_repo.get().await.unwrap();
    assert!(tells_all(&serde_json::to_value(stored).unwrap()));
}

/// Neither the blanks a visitor is shown, which a member could save over their own words, nor the
/// words themselves.
#[tokio::test]
async fn a_caller_the_pond_cannot_place_is_told_to_ask_again_for_what_the_household_wrote() {
    let home = household_with_agents().await;
    sqlx::query("ALTER TABLE profiles RENAME TO unreadable")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    for uri in [
        "/api/v1/settings",
        "/api/v1/skills",
        "/api/v1/recipes",
        "/api/v1/agents/voice",
        "/api/v1/agents/prefills",
        "/api/v1/prompts",
        "/api/v1/prompts/balanced",
        "/api/v1/agent/extras",
    ] {
        let (status, body) = home.send(Method::GET, uri, LIZ, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {body}");
        let told = body["error"].as_str().unwrap();
        assert!(told.contains("try again"), "{uri}: {body}");
    }
    let (status, body) = names_an_agent(&home, LIZ, "clini").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains("saved agent"), "{body}");
}

// Agents, skills and long tasks

/// What the household wrote over the `balanced` prompt, in one of its own, and as a note.
const EDITED: &str = "Liz is on nights";

/// The household's own agent, Liz's, and one Ada saved, a household skill, and prompts it edited.
async fn household_with_agents() -> Household {
    let home = household_with(|state| {
        let pool = state.db.system.clone();
        state.recipe_repo = Some(Arc::new(SqliteRecipeRepository::new(pool.clone())));
        state.skill_repo = Some(Arc::new(SqliteSkillRepository::new(pool.clone())));
        state.prompt_template_repo =
            Some(Arc::new(SqlitePromptTemplateRepository::new(pool.clone())));
        state.prompt_extra_repo = Some(Arc::new(SqlitePromptExtraRepository::new(pool)));
    })
    .await;
    for (name, owner) in [
        ("bins", None),
        ("clinic", Some(home.liz.clone())),
        ("guide", Some(home.ada.clone())),
    ] {
        let agent = AgentRecipe {
            id: format!("r-{name}"),
            name: name.into(),
            description: format!("The {name} one"),
            yaml: format!(
                "title: {name}\ndescription: {name}\nprompt: words of {name}\n\
                 giap_role:\n  tool_groups: []\n"
            ),
            active: true,
            created_at: chrono::Utc::now().to_rfc3339(),
            owner_profile_id: owner,
            template: None,
        };
        let repo = home.state.recipe_repo.as_ref().unwrap();
        repo.upsert(&agent).await.unwrap();
    }
    let skill = UserSkill {
        id: "k".into(),
        name: "morning".into(),
        description: "For the school run".into(),
        icon: "bell".into(),
        content: "The gate code is on the fridge".into(),
        active: true,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let skills = home.state.skill_repo.as_ref().unwrap();
    skills.create(&skill).await.unwrap();
    let (concise, about_concise) = builtin_template_content("concise").unwrap();
    for (name, content, description, is_customized) in [
        ("balanced", EDITED, EDITED, true),
        ("bedtime", EDITED, EDITED, true),
        ("concise", concise, about_concise, false),
    ] {
        let template = PromptTemplate {
            name: name.into(),
            content: content.into(),
            description: description.into(),
            is_system: name != "bedtime",
            is_customized,
            factory_version: FACTORY_VERSION,
            updated_at: String::new(),
        };
        let prompts = home.state.prompt_template_repo.as_ref().unwrap();
        prompts.upsert(&template).await.unwrap();
    }
    let note = PromptExtra {
        key: "quiet".into(),
        instruction: EDITED.into(),
        active: true,
        sort_order: 3,
        profile_id: None,
    };
    let notes = home.state.prompt_extra_repo.as_ref().unwrap();
    notes.upsert(&note).await.unwrap();
    home
}

/// What checking a draft that hands its work to the agent `name` answers.
async fn names_an_agent(home: &Household, token: &str, name: &str) -> (StatusCode, Value) {
    let yaml = format!(
        "title: Draft\ndescription: d\nprompt: go\ngiap_role:\n  tool_groups: []\n  \
         hooks:\n    after:\n      - hand_to: {name}\n"
    );
    let uri = "/api/v1/recipes/validate";
    home.send(Method::POST, uri, token, Some(json!({"yaml": yaml})))
        .await
}

/// The names in the list at `uri`, by the field `key` of each entry of `list`.
fn names(list: &Value, key: &str) -> Vec<String> {
    let mut names: Vec<String> = list
        .as_array()
        .expect("a list")
        .iter()
        .map(|entry| entry[key].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_visitor_is_shown_and_runs_only_the_agents_they_saved() {
    let home = household_with_agents().await;
    let every = vec!["bins", "clinic", "guide"];
    for (token, own) in [
        (JERRY, every.clone()),
        (LIZ, every.clone()),
        (ADA, vec!["guide"]),
        (TABLET, vec![]),
    ] {
        let (status, listed) = home.send(Method::GET, "/api/v1/recipes", token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(names(&listed, "name"), own, "{token}");

        let uri = "/api/v1/agents/prefills";
        let (status, body) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
        let mut kept = names(&body["agents"], "agent");
        kept.retain(|name| every.contains(&name.as_str()));
        assert_eq!(kept, own, "{token}");

        for name in &every {
            let uri = format!("/api/v1/recipes/{name}/run");
            let ask = json!({"parameters": {}});
            let (status, body) = home.send(Method::POST, &uri, token, Some(ask)).await;
            match own.contains(name) {
                true => assert_ne!(status, StatusCode::NOT_FOUND, "{token} {name}: {body}"),
                false => {
                    assert_eq!(status, StatusCode::NOT_FOUND, "{token} {name}: {body}");
                    assert!(!body.to_string().contains("words of"), "{body}");
                }
            }
        }
    }

    only_jerry_stays(&home).await;
    let (_, listed) = home
        .send(Method::GET, "/api/v1/recipes", TABLET, None)
        .await;
    assert!(names(&listed, "name").contains(&"bins".to_string()));
}

#[tokio::test]
async fn a_visitor_reads_what_a_skill_is_for_and_not_what_it_says() {
    let home = household_with_agents().await;
    for (token, content) in [
        (JERRY, "The gate code is on the fridge"),
        (LIZ, "The gate code is on the fridge"),
        (ADA, ""),
        (TABLET, ""),
    ] {
        let (status, listed) = home.send(Method::GET, "/api/v1/skills", token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(listed[0]["name"], "morning", "{token}");
        assert_eq!(listed[0]["description"], "For the school run", "{token}");
        assert_eq!(listed[0]["content"], content, "{token}");
    }
}

/// A client may send the whole skill back, once its member is one of the household.
#[tokio::test]
async fn a_skill_read_by_a_visitor_is_not_saved_back_blank() {
    let home = household_with_agents().await;
    let (_, listed) = home.send(Method::GET, "/api/v1/skills", ADA, None).await;
    let shown = listed[0].clone();
    let (status, body) = home
        .send(Method::PUT, "/api/v1/skills/k", LIZ, Some(shown))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let skills = home.state.skill_repo.as_ref().unwrap();
    let kept = skills.get("k").await.unwrap().unwrap();
    assert_eq!(kept.content, "The gate code is on the fridge");
}

/// A near miss is answered with the name it is near, so it may only be one the caller is shown.
#[tokio::test]
async fn a_draft_checked_for_a_visitor_names_no_agent_they_cannot_see() {
    let home = household_with_agents().await;
    for token in [JERRY, LIZ] {
        let (status, near) = names_an_agent(&home, token, "clini").await;
        assert_eq!(status, StatusCode::OK, "{near}");
        assert!(near.to_string().contains("`clinic`"), "{token}: {near}");
        let (_, right) = names_an_agent(&home, token, "clinic").await;
        assert!(!right.to_string().contains("no saved agent"), "{right}");
    }
    for token in [ADA, TABLET] {
        let (status, near) = names_an_agent(&home, token, "clini").await;
        assert_eq!(status, StatusCode::OK, "{near}");
        assert!(!near.to_string().contains("clinic"), "{token}: {near}");
        // A right guess reads as a wrong one does.
        let (_, right) = names_an_agent(&home, token, "clinic").await;
        let (_, wrong) = names_an_agent(&home, token, "zzzzzz").await;
        assert_eq!(
            right.to_string().replace("clinic", "zzzzzz"),
            wrong.to_string(),
            "{token}"
        );
    }
    let (_, own) = names_an_agent(&home, ADA, "guide").await;
    assert!(!own.to_string().contains("no saved agent"), "{own}");
}

/// An edited built-in still says it is edited, so nobody takes the shipped text for the one in use.
#[tokio::test]
async fn a_visitor_reads_the_prompts_and_notes_without_what_the_household_wrote() {
    let home = household_with_agents().await;
    let (balanced, about) = builtin_template_content("balanced").unwrap();
    let (concise, _) = builtin_template_content("concise").unwrap();
    for (token, told) in [(JERRY, true), (LIZ, true), (ADA, false), (TABLET, false)] {
        let uri = "/api/v1/prompts";
        let (status, listed) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(listed.to_string().contains(EDITED), told, "{token}");
        let shown = |name: &str| {
            let mut all = listed.as_array().unwrap().iter();
            all.find(|t| t["name"] == name).unwrap().clone()
        };
        for (name, content, description) in [("balanced", balanced, about), ("bedtime", "", "")] {
            let template = shown(name);
            let want = if told {
                (EDITED, EDITED)
            } else {
                (content, description)
            };
            assert_eq!(template["content"], want.0, "{token} {name}");
            assert_eq!(template["description"], want.1, "{token} {name}");
            assert_eq!(template["is_customized"], true, "{token} {name}");
            assert_eq!(template["updated_at"] != "", told, "{token} {name}");
            let uri = format!("/api/v1/prompts/{name}");
            let (status, one) = home.send(Method::GET, &uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "{token}: {one}");
            assert_eq!(one, template, "{token} {name}");
        }
        assert_eq!(shown("concise")["content"], concise, "{token}");
        assert_ne!(shown("concise")["updated_at"], "", "{token}");

        let uri = "/api/v1/agent/extras";
        let (status, notes) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {notes}");
        let words = if told { EDITED } else { "" };
        assert_eq!(
            notes,
            json!([{"key": "quiet", "instruction": words, "active": true, "sort_order": 3}]),
            "{token}"
        );
    }

    only_jerry_stays(&home).await;
    let (_, listed) = home
        .send(Method::GET, "/api/v1/prompts", TABLET, None)
        .await;
    assert!(listed.to_string().contains(EDITED), "a home of one");
}

/// Shared with the household, which a guest is not one of.
#[tokio::test]
async fn a_guest_opens_and_lists_no_card_a_member_shared() {
    let home = household().await;
    let cards = "/api/v1/saved-items";
    let mut ids = Vec::new();
    for (token, title, collection) in [(LIZ, "Gate codes", "House"), (ADA, "Museum", "Trips")] {
        let card = json!({
            "kind": "note", "title": title, "body": "For later", "collection": collection,
        });
        let (status, kept) = home.send(Method::POST, cards, token, Some(card)).await;
        assert_eq!(status, StatusCode::CREATED, "{kept}");
        ids.push(kept["id"].as_str().unwrap().to_string());
    }
    let shared = format!("{cards}/{}", ids[0]);
    let share = Some(json!({"shared": true}));
    let (status, body) = home.send(Method::PATCH, &shared, LIZ, share).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (token, titles, collections, opens) in [
        (JERRY, vec!["Gate codes"], vec!["House"], StatusCode::OK),
        (LIZ, vec!["Gate codes"], vec!["House"], StatusCode::OK),
        (ADA, vec!["Museum"], vec!["Trips"], StatusCode::NOT_FOUND),
        (TABLET, vec![], vec![], StatusCode::FORBIDDEN),
    ] {
        let (status, listed) = home.send(Method::GET, cards, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(names(&listed, "title"), titles, "{token}");
        let uri = format!("{cards}/collections");
        let (status, listed) = home.send(Method::GET, &uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(names(&listed, "name"), collections, "{token}");
        let (status, body) = home.send(Method::GET, &shared, token, None).await;
        assert_eq!(status, opens, "{token}: {body}");
    }
    let watch = format!("{shared}/watch");
    let (status, _) = home.send(Method::POST, &watch, ADA, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Work nobody owns is the household's. A visitor's own is theirs whoever else is told of it.
#[tokio::test]
async fn a_visitor_neither_lists_opens_nor_stops_the_households_long_tasks() {
    let home = household().await;
    let tasks = SqliteLongTaskRepository::new(home.state.db.system.clone());
    let start = |scope: ProfileScope, goal: &str| {
        let budget = LongTaskBudget::new(12, None).unwrap();
        LongTask::start(scope, None, goal, None, budget, chrono::Utc::now()).unwrap()
    };
    let house = start(ProfileScope::Household, "plan the week");
    let adas = start(ProfileScope::Owner(home.ada.clone()), "find a museum");
    for task in [&house, &adas] {
        tasks.create_task(task).await.unwrap();
    }

    for (token, goals) in [
        (JERRY, vec!["plan the week"]),
        (LIZ, vec!["plan the week"]),
        (ADA, vec!["find a museum"]),
        (TABLET, vec![]),
    ] {
        let uri = "/api/v1/long-tasks";
        let (status, listed) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        assert_eq!(names(&listed, "goal"), goals, "{token}");
    }

    let of_house = format!("/api/v1/long-tasks/{}", house.id());
    for (token, refused) in [
        (ADA, StatusCode::NOT_FOUND),
        // Nobody's phone has no tasks at all, so it is told so before any is looked for.
        (TABLET, StatusCode::FORBIDDEN),
    ] {
        for (method, uri) in [
            (Method::GET, of_house.clone()),
            (Method::GET, format!("{of_house}/report")),
            (Method::POST, format!("{of_house}/cancel")),
            (Method::POST, format!("{of_house}/extend")),
        ] {
            let (status, body) = home.send(method, &uri, token, None).await;
            assert_eq!(status, refused, "{token} {uri}: {body}");
        }
    }
    let (_, line) = home
        .send(Method::GET, "/api/v1/long-tasks/queue", ADA, None)
        .await;
    assert!(!line.to_string().contains("plan the week"), "{line}");
    let kept = tasks.get_task(house.id()).await.unwrap().unwrap();
    assert!(!kept.state().is_terminal(), "still to be done");
    let (status, body) = home.send(Method::GET, &of_house, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A note for nobody in particular is the household's.
#[tokio::test]
async fn a_guest_neither_reads_nor_removes_the_households_notes() {
    let home = household().await;
    let notes = SqliteAgentNotes::new(home.state.db.system.clone());
    for (id, owner) in [("house", None), ("adas", Some(home.ada.clone()))] {
        let note = AgentNote {
            id: id.into(),
            profile_id: owner,
            kind: NoteKind::Lesson,
            text: format!("about {id}"),
            created_at: chrono::Utc::now(),
        };
        notes.add(note).await.unwrap();
    }
    for (token, texts) in [
        (LIZ, vec!["about house"]),
        (JERRY, vec!["about house"]),
        (ADA, vec!["about adas"]),
    ] {
        let (status, body) = home
            .send(Method::GET, "/api/v1/me/notes", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
        assert_eq!(names(&body["lessons"], "text"), texts, "{token}");
    }
    let uri = "/api/v1/me/notes/house";
    let (status, _) = home.send(Method::DELETE, uri, ADA, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = home.send(Method::DELETE, uri, LIZ, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "it was left for a member");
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

/// What a camera rule and a power cut say is the household's, and so is the screen a press opens.
#[tokio::test]
async fn a_notice_that_opens_a_camera_or_the_reliability_report_reaches_no_visitor() {
    let (home, notices) = household_with_notices().await;
    let camera = OpenScreen::VisionEvents {
        camera_id: Some("gate".into()),
    };
    let parcel = Notification {
        data: Some(camera.data()),
        ..notice("parcel", "A package at the gate")
    };
    let cut = Notification {
        data: marked(Some(OpenScreen::Reliability.data()), LEADS_MORNING_KEY),
        ..notice("cut", "Your Pond lost power")
    };
    for sent in [&parcel, &cut] {
        notices.sender.broadcast(sent.clone()).await.unwrap();
    }

    for token in [ADA, TABLET] {
        // Both held for quiet hours: the summary the cut leads opens what the cut does.
        let device = device_of(&home, token).await;
        let held = [&parcel, &cut].map(|n| HeldNotice {
            notification: Notification {
                target: device.clone(),
                ..n.clone()
            },
            household: true,
        });
        let summary = morning_notice(&device, &held, chrono::Utc::now(), "UTC");
        assert_eq!(summary.data.as_ref().unwrap()["open"], "reliability");
        notices.sender.hand_over(summary).await.unwrap();

        for list in ["pending", "history"] {
            assert!(
                titles(&home, list, token).await.is_empty(),
                "{token} {list}"
            );
        }
    }

    for token in [JERRY, LIZ] {
        let uri = "/api/v1/notifications/history";
        let (status, body) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let read = body["notifications"].as_array().unwrap();
        let opens = |id: &str| {
            let found = read.iter().find(|n| n["id"] == id);
            found.unwrap_or_else(|| panic!("{token} has no {id}: {body}"))["data"].clone()
        };
        assert_eq!(opens("parcel")["open"], "vision_events", "{token}");
        assert_eq!(opens("parcel")["camera_id"], "gate", "{token}");
        assert_eq!(opens("cut")["open"], "reliability", "{token}");
    }
}

/// The summary is in no history, so its own id has to say whether a visitor's phone may have it.
#[tokio::test]
async fn a_visitor_reads_a_quiet_hours_summary_only_of_their_own_notices() {
    let (home, notices) = household_with_notices().await;
    for token in [ADA, TABLET] {
        let device = device_of(&home, token).await;
        let uri = format!("/api/v1/notifications/stream?device_id={device}");
        let mut stream = open(&home, &uri, token)
            .await
            .into_body()
            .into_data_stream();
        let quiet = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
        assert!(quiet.is_err(), "nothing was waiting for {token}");

        // The household's first, so the stream has passed it over once the other arrives.
        for (household, words) in [(true, "Somebody at the gate"), (false, "Take your tablets")] {
            let held = ["first", "second"].map(|id| HeldNotice {
                notification: Notification {
                    target: device.clone(),
                    ..notice(id, words)
                },
                household,
            });
            let summary = morning_notice(&device, &held, chrono::Utc::now(), "UTC");
            notices.sender.hand_over(summary).await.unwrap();
        }
        let heard = heard_until(&mut stream, "Take your tablets").await;
        assert!(!heard.contains("at the gate"), "{token}: {heard}");

        let uri = "/api/v1/notifications/pending";
        let (status, body) = home.send(Method::GET, uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let waiting = body["notifications"].as_array().unwrap();
        assert_eq!(waiting.len(), 1, "{token}: {body}");
        let said = waiting[0]["body"].as_str().unwrap();
        assert!(said.contains("Take your tablets"), "{token}: {said}");
    }
}

/// Told to the phone the conversation was begun on, and to nobody else's.
#[tokio::test]
async fn a_visitors_cut_turn_is_said_to_be_answered_on_their_phone_alone() {
    let (home, _) = household_with_notices().await;
    let sessions = home.state.session_storage.clone();
    sessions.create_session("cut".into()).await.unwrap();
    let tablet = device_of(&home, TABLET).await;
    sessions
        .mark_surface("cut", SessionSurface::Phone, Some(&tablet))
        .await
        .unwrap();
    let asked = SessionMessage::new("c1".into(), "cut".into(), ChatMessage::user("Is it late?"));
    sessions.add_message("cut".into(), asked).await.unwrap();
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    assert_eq!(answer_cut_turns(home.state.clone(), since).await, 1);

    let said = "Goose answered after restarting";
    for list in ["pending", "history"] {
        assert_eq!(titles(&home, list, TABLET).await, [said], "{list}");
        for token in [JERRY, LIZ, ADA] {
            assert!(
                titles(&home, list, token).await.is_empty(),
                "{token} {list}"
            );
        }
    }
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
    assert!(!sent.unknown_follow_up, "a typed turn is no voice's: {uri}");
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
