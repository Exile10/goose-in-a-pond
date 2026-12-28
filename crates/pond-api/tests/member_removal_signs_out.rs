//! Removing a member signs their phones out at once: their tokens stop working, their open streams
//! and turns end, and nothing made for them pairs a phone later. Without that, a removed member's
//! phone in a home of two is linked to nobody, and so is taken for the one person left: the owner.
//!
//! Every phone here pairs as a phone does, so its tokens and its device row are the pond's own.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use futures::StreamExt;
use pond_api::runs::{RunHandle, RunOwner, RunPolicy};
use pond_api::test_support::{pair_phone, TestState, TEST_SPKI_PIN};
use pond_api::{build_router, AppState};
use pond_core::mcp::ports::notification::{Notification, NotificationSender};
use pond_core::security::domain::pairing_lock::PairingClaim;
use pond_core::security::ports::handshake::Handshake;
use pond_core::security::ports::remote_access::RemoteRevocation;
use pond_core::user_data::domain::profile::CreateProfileRequest;
use pond_infra::broadcast_notification_sender::BroadcastNotificationSender;
use pond_infra::sqlite_handshake::SqliteHandshakeAdapter;
use pond_infra::sqlite_notification_queue::SqliteNotificationQueue;
use pond_infra::sqlite_notification_recipients::SqliteNotificationRecipients;
use pond_infra::sqlite_prompt_extra::SqlitePromptExtraRepository;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Stands in for the remote-access runtime: what it was asked to end, or a disk that refuses.
#[derive(Default)]
struct Queue {
    failing: AtomicBool,
    devices: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl RemoteRevocation for Queue {
    async fn queue(&self, device_id: &str) -> anyhow::Result<()> {
        if self.failing.load(Ordering::SeqCst) {
            anyhow::bail!("storage unavailable");
        }
        self.devices.lock().unwrap().push(device_id.to_owned());
        Ok(())
    }

    async fn enrolled_devices(&self) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

struct Pond {
    host: axum::Router,
    lan: axum::Router,
    state: Arc<AppState>,
    handshake: Arc<SqliteHandshakeAdapter>,
    queue: Arc<Queue>,
    jerry: String,
    grace: String,
    _dir: tempfile::TempDir,
}

struct Phone {
    token: String,
    refresh: String,
}

/// A home of two: Jerry, the owner, and Grace, a member.
async fn pond() -> Pond {
    let TestState {
        mut state,
        handshake,
        dir,
    } = pond_api::test_support::app_state().await;
    let pool = state.db.system.clone();
    let notices = Arc::new(SqliteNotificationQueue::new(pool.clone()));
    let (tx, _) = tokio::sync::broadcast::channel::<Notification>(64);
    let sender: Arc<dyn NotificationSender> = Arc::new(
        BroadcastNotificationSender::new(tx.clone(), notices.clone(), None)
            .with_household_recipients(Arc::new(SqliteNotificationRecipients::new(pool.clone()))),
    );
    state.notification_tx = tx;
    state.notification_queue = Some(notices);
    state.notification_sender = Some(sender);
    state.prompt_extra_repo = Some(Arc::new(SqlitePromptExtraRepository::new(pool)));

    let member = |name: &str| CreateProfileRequest {
        display_name: name.into(),
        avatar_emoji: "duck".into(),
    };
    let jerry = state.profile_repo.create(member("Jerry")).await.unwrap().id;
    let grace = state.profile_repo.create(member("Grace")).await.unwrap().id;
    assert!(handshake.set_pairing_owner(&jerry, false).await.unwrap());

    let state = Arc::new(state);
    let queue = Arc::new(Queue::default());
    let from = |address: [u8; 4]| {
        build_router(state.clone(), std::path::PathBuf::from("pond-desktop/dist"))
            .layer(axum::Extension(queue.clone() as Arc<dyn RemoteRevocation>))
            .layer(MockConnectInfo(SocketAddr::from((address, 40_000))))
    };
    // Pairing is limited by address for the whole process, so each home has one of its own.
    static HOMES: AtomicU8 = AtomicU8::new(1);
    let home = HOMES.fetch_add(1, Ordering::Relaxed);
    Pond {
        host: from([127, 0, 0, home]),
        lan: from([192, 168, 1, 50]),
        state: state.clone(),
        handshake,
        queue: queue.clone(),
        jerry,
        grace,
        _dir: dir,
    }
}

/// A phone paired with a code made for `member`. The code is approved, as the host's own is, so the
/// pairing lock does not hold it.
async fn paired(pond: &Pond, id: &str, member: Option<&str>) -> Phone {
    let code = pond.handshake.issue_pairing_code_for(member).await.unwrap();
    pond.handshake
        .mark_pairing_code_approved(&code.code)
        .await
        .unwrap();
    let (status, body) = pair_phone(&pond.host, &code.code, id, TEST_SPKI_PIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], true, "{body}");
    Phone {
        token: body["session_token"].as_str().unwrap().to_string(),
        refresh: body["refresh_token"].as_str().unwrap().to_string(),
    }
}

/// The answer's head, for a stream whose body has no end.
async fn open(
    pond: &Pond,
    method: Method,
    uri: &str,
    phone: &Phone,
    body: Option<Value>,
) -> axum::response::Response {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", phone.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    pond.lan.clone().oneshot(request).await.unwrap()
}

async fn send(
    pond: &Pond,
    method: Method,
    uri: &str,
    phone: &Phone,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = open(pond, method, uri, phone, body).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn remove(pond: &Pond, member: &str, by: &Phone) -> (StatusCode, Value) {
    let uri = format!("/api/v1/profiles/{member}");
    send(pond, Method::DELETE, &uri, by, None).await
}

async fn refresh(pond: &Pond, phone: &Phone) -> Value {
    let body = json!({ "refresh_token": phone.refresh });
    let (status, answer) = send(
        pond,
        Method::POST,
        "/api/v1/handshake/refresh",
        phone,
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
}

async fn me(pond: &Pond, phone: &Phone) -> (StatusCode, Value) {
    send(pond, Method::GET, "/api/v1/devices/self", phone, None).await
}

/// How many notices of a removed device wait for `phone`.
async fn removals_told(pond: &Pond, phone: &Phone) -> usize {
    let (status, body) = send(
        pond,
        Method::GET,
        "/api/v1/notifications/pending",
        phone,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["notifications"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|notice| notice["data"]["kind"] == "device_removed")
        .count()
}

fn running_turn(pond: &Pond, device: &str) -> Arc<RunHandle> {
    let owner = RunOwner::Device(device.into());
    let run = RunHandle::new(format!("chat-{device}"), owner, RunPolicy::Detached);
    pond.state.runs.registry.insert(run.clone()).unwrap();
    run
}

#[tokio::test]
async fn in_a_home_of_two_a_removed_members_phone_is_refused_not_taken_for_the_owner() {
    let pond = pond().await;
    let jerrys = paired(&pond, "phone-jerry", Some(&pond.jerry)).await;
    let jerrys_other = paired(&pond, "tablet-jerry", Some(&pond.jerry)).await;
    let graces = paired(&pond, "phone-grace", Some(&pond.grace)).await;
    let graces_other = paired(&pond, "tablet-grace", Some(&pond.grace)).await;
    let nobodys = paired(&pond, "kitchen", None).await;
    let graces_turn = running_turn(&pond, "phone-grace");
    let jerrys_turn = running_turn(&pond, "phone-jerry");

    let (status, body) = remove(&pond, &pond.grace, &jerrys).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut named: Vec<_> = body["signed_out"]["devices"]
        .as_array()
        .expect("the devices signed out")
        .iter()
        .map(|d| (d["id"].as_str().unwrap(), d["name"].as_str().unwrap()))
        .collect();
    named.sort_unstable();
    assert_eq!(
        named,
        [
            ("phone-grace", "phone-grace"),
            ("tablet-grace", "tablet-grace")
        ]
    );
    assert_eq!(body["unlinked_devices"], 1, "the kitchen tablet: {body}");

    // What Grace's phones would have been: linked to nobody, in a home with one person left.
    let (status, unlinked) = me(&pond, &nobodys).await;
    assert_eq!(status, StatusCode::OK, "{unlinked}");
    assert_eq!(unlinked["role"], "owner", "{unlinked}");
    for phone in [&graces, &graces_other] {
        for uri in ["/api/v1/devices/self", "/api/v1/logs", "/api/v1/settings"] {
            let (status, body) = send(&pond, Method::GET, uri, phone, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        }
        let answer = refresh(&pond, phone).await;
        assert_eq!(answer["accepted"], false, "{answer}");
        assert!(answer["session_token"].is_null(), "{answer}");
    }

    let mut queued = pond.queue.devices.lock().unwrap().clone();
    queued.sort_unstable();
    assert_eq!(queued, ["phone-grace", "tablet-grace"], "each once");
    assert!(graces_turn.cancel.is_cancelled());
    assert!(!jerrys_turn.cancel.is_cancelled());
    assert_eq!(me(&pond, &jerrys).await.0, StatusCode::OK);
    assert_eq!(removals_told(&pond, &jerrys_other).await, 2);
    assert_eq!(removals_told(&pond, &jerrys).await, 0, "he did it himself");
}

#[tokio::test]
async fn when_remote_access_cannot_be_ended_nothing_is_removed() {
    let pond = pond().await;
    let jerrys = paired(&pond, "phone-jerry", Some(&pond.jerry)).await;
    let graces = paired(&pond, "phone-grace", Some(&pond.grace)).await;
    let notes = format!("/api/v1/profiles/{}/notes", pond.grace);
    let (status, body) = send(
        &pond,
        Method::PUT,
        &format!("{notes}/tea"),
        &graces,
        Some(json!({ "instruction": "Grace takes her tea without sugar." })),
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
    let turn = running_turn(&pond, "phone-grace");

    pond.queue.failing.store(true, Ordering::SeqCst);
    let (status, body) = remove(&pond, &pond.grace, &jerrys).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "revocation_unavailable");

    let (status, seen) = me(&pond, &graces).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(seen["profile"]["id"], pond.grace.as_str(), "{seen}");
    let (status, kept) = send(&pond, Method::GET, &notes, &graces, None).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["notes"].as_array().map(Vec::len), Some(1), "{kept}");
    assert!(!turn.cancel.is_cancelled());

    pond.queue.failing.store(false, Ordering::SeqCst);
    let (status, body) = remove(&pond, &pond.grace, &jerrys).await;
    assert_eq!(status, StatusCode::OK, "tried again: {body}");
    assert_eq!(me(&pond, &graces).await.0, StatusCode::UNAUTHORIZED);
}

/// `phone`'s notice stream, read in the background: what it carries, and the end of the channel
/// once it ends.
async fn notices(
    pond: &Pond,
    device: &str,
    phone: &Phone,
) -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let uri = format!("/api/v1/notifications/stream?device_id={device}");
    let answer = open(pond, Method::GET, &uri, phone, None).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let mut stream = answer.into_body().into_data_stream();
    let (carried, heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(chunk)) = stream.next().await {
            let _ = carried.send(String::from_utf8_lossy(&chunk).into_owned());
        }
    });
    heard
}

/// Waits real time, for the check comes every five seconds.
#[tokio::test]
async fn a_removed_members_open_stream_ends_and_another_members_goes_on() {
    let pond = pond().await;
    let jerrys = paired(&pond, "phone-jerry", Some(&pond.jerry)).await;
    let graces = paired(&pond, "phone-grace", Some(&pond.grace)).await;
    let mut jerry_hears = notices(&pond, "phone-jerry", &jerrys).await;
    let mut grace_hears = notices(&pond, "phone-grace", &graces).await;
    // What was waiting comes first, then nothing, with the stream still open.
    let quiet = Duration::from_millis(200);
    while let Ok(Some(_)) = tokio::time::timeout(quiet, grace_hears.recv()).await {}
    assert!(!grace_hears.is_closed(), "her stream ended before she left");

    // A routine refresh replaces Jerry's token while his stream is open.
    let renewed = refresh(&pond, &jerrys).await;
    assert_eq!(renewed["accepted"], true, "{renewed}");
    let jerrys = Phone {
        token: renewed["session_token"].as_str().unwrap().to_string(),
        refresh: renewed["refresh_token"].as_str().unwrap().to_string(),
    };
    let (status, body) = remove(&pond, &pond.grace, &jerrys).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let ended = async { while grace_hears.recv().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(8), ended)
        .await
        .expect("a removed member's stream was left open");

    // His stream began first, so by now it has been checked as well.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let notice = Notification {
        id: "tea".into(),
        target: "phone-jerry".into(),
        category: "info".into(),
        title: "Tea is ready".into(),
        body: String::new(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        data: None,
    };
    pond.state.notification_tx.send(notice).unwrap();
    let told = async {
        while let Some(heard) = jerry_hears.recv().await {
            if heard.contains("Tea is ready") {
                return true;
            }
        }
        false
    };
    let told = tokio::time::timeout(Duration::from_secs(5), told)
        .await
        .expect("Jerry's stream says nothing");
    assert!(told, "Jerry's stream was ended too");
}

#[tokio::test]
async fn neither_a_held_phone_nor_an_unused_code_of_a_removed_members_is_let_in() {
    let pond = pond().await;
    let jerrys = paired(&pond, "phone-jerry", Some(&pond.jerry)).await;

    // Grace's new phone asks, and is let in, but has not collected its pairing.
    let code = pond
        .handshake
        .issue_pairing_code_for(Some(&pond.grace))
        .await
        .unwrap()
        .code;
    let (status, held) = pair_phone(&pond.host, &code, "phone-grace", TEST_SPKI_PIN).await;
    assert_eq!(status, StatusCode::OK, "{held}");
    let request = &held["pairing_request"];
    let (id, secret) = (
        request["request_id"].as_str().expect("the lock holds it"),
        request["claim_secret"].as_str().unwrap(),
    );
    assert!(pond
        .handshake
        .decide_pairing_request(id, true, Some("phone-jerry"), None)
        .await
        .unwrap());
    // And another code of hers was never used.
    let unused = pond
        .handshake
        .issue_pairing_code_for(Some(&pond.grace))
        .await
        .unwrap()
        .code;

    let (status, body) = remove(&pond, &pond.grace, &jerrys).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signed_out"]["devices"], json!([]), "none had paired");

    let claim = pond.handshake.claim_pairing_request(id, secret).await;
    assert_eq!(claim.unwrap(), PairingClaim::Gone);
    let (_, refused) = pair_phone(&pond.host, &unused, "phone-grace", TEST_SPKI_PIN).await;
    assert_ne!(refused["accepted"], true, "{refused}");
    assert!(refused["session_token"].is_null(), "{refused}");
    let registry = &pond.state.device_registry;
    assert!(registry.get_device("phone-grace").await.unwrap().is_none());
}

#[tokio::test]
async fn a_removal_that_is_refused_signs_nobody_out() {
    let pond = pond().await;
    let jerrys = paired(&pond, "phone-jerry", Some(&pond.jerry)).await;
    let graces = paired(&pond, "phone-grace", Some(&pond.grace)).await;

    let (status, body) = remove(&pond, &pond.jerry, &jerrys).await;
    assert_eq!(status, StatusCode::CONFLICT, "the owner: {body}");
    let (status, body) = remove(&pond, &pond.jerry, &graces).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not hers to do: {body}");

    assert!(pond.queue.devices.lock().unwrap().is_empty());
    for phone in [&jerrys, &graces] {
        assert_eq!(me(&pond, phone).await.0, StatusCode::OK);
    }
}
