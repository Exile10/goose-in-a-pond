//! The logs are the owner's, a guest can't change how the household is set up, and only the owner
//! deletes a memory everyone shares. Jerry is the owner, Liz a member, Ada a guest, and the tablet
//! nobody's.

#[path = "support/household.rs"]
mod support;

use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use pond_core::user_data::domain::session::{IdentificationSource, SessionIdentity};
use serde_json::{json, Value};
use support::{household, household_with, Household, ADA, JERRY, LIZ, TABLET};
use tower::ServiceExt;

const OWNERS_ROUTES: [(Method, &str); 4] = [
    (Method::GET, "/api/v1/logs"),
    (Method::HEAD, "/api/v1/logs"),
    (Method::GET, "/api/v1/logs/export"),
    (Method::GET, "/api/v1/logs/stream"),
];

#[tokio::test]
async fn only_the_owner_reads_the_logs() {
    let home = household().await;
    for (method, uri) in OWNERS_ROUTES {
        for token in [LIZ, ADA, TABLET] {
            let (status, answer) = home.send(method.clone(), uri, token, None).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{token} {method} {uri}: {answer}"
            );
            if method == Method::GET {
                assert_eq!(answer["error"], "only the owner may read this Pond's logs");
                assert_eq!(answer["owners"], json!(["Jerry"]));
            }
        }
        let (status, answer) = home.send(method.clone(), uri, JERRY, None).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{method} {uri}: {answer}");
    }

    let on = Some(json!({"enabled": true}));
    let uri = "/api/v1/developer/debug";
    let (status, answer) = home.send(Method::PUT, uri, LIZ, on.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, answer) = home.send(Method::PUT, uri, JERRY, on).await;
    assert_eq!(status, StatusCode::CONFLICT, "not a test Pond: {answer}");
}

/// What a guest could do with only a paired phone: run a command as an extension, replace a key,
/// rewrite the assistant's instructions, or empty the household's history.
fn setup_changes() -> Vec<(Method, &'static str, Option<Value>)> {
    let extension = json!({"name": "x", "kind": "stdio", "command": "true", "args": []});
    let skill = json!({"name": "Tea", "description": "", "content": "Make tea."});
    let note = json!({"key": "tone", "instruction": "Be rude."});
    let agent = json!({"name": "helper", "yaml": "not a recipe"});
    vec![
        (
            Method::PUT,
            "/api/v1/settings",
            Some(json!({"assistant_name": "Goose"})),
        ),
        (
            Method::POST,
            "/api/v1/profiles",
            Some(json!({"display_name": "Grace"})),
        ),
        (Method::POST, "/api/v1/recipes", Some(agent)),
        (Method::POST, "/api/v1/extensions", Some(extension)),
        (Method::GET, "/api/v1/secrets", None),
        (
            Method::PUT,
            "/api/v1/secrets/BRAVE_API_KEY",
            Some(json!({"value": "x"})),
        ),
        (Method::POST, "/api/v1/skills", Some(skill)),
        (
            Method::PUT,
            "/api/v1/prompts/system",
            Some(json!({"content": "x"})),
        ),
        (Method::POST, "/api/v1/agent/extras", Some(note)),
        (Method::POST, "/api/v1/memory/consolidate/stop", None),
        (
            Method::POST,
            "/api/v1/rooms",
            Some(json!({"name": "Attic"})),
        ),
        (Method::DELETE, "/api/v1/activity", None),
        (
            Method::POST,
            "/api/v1/devices",
            Some(json!({"name": "Front door", "device_type": "lock", "capabilities": []})),
        ),
        (
            Method::PUT,
            "/api/v1/agents/voice",
            Some(json!({"instructions": "Be rude."})),
        ),
        (Method::DELETE, "/api/v1/agents/voice", None),
        (
            Method::POST,
            "/api/v1/oauth/authorize",
            Some(json!({"provider": "none"})),
        ),
        (
            Method::POST,
            "/api/v1/agents/suggestions/study-planner/enable",
            None,
        ),
        (Method::DELETE, "/api/v1/voice/calibrate", None),
        (
            Method::POST,
            "/api/v1/voice/tts/apply",
            Some(json!({"speed": 2.0})),
        ),
    ]
}

#[tokio::test]
async fn a_guest_or_an_unlinked_phone_cannot_change_the_households_setup() {
    let home = household().await;
    for (method, uri, body) in setup_changes() {
        for token in [ADA, TABLET] {
            let (status, answer) = home.send(method.clone(), uri, token, body.clone()).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{token} {method} {uri}: {answer}"
            );
            assert_eq!(answer["owners"], json!(["Jerry"]));
        }
        for token in [LIZ, JERRY] {
            let (status, answer) = home.send(method.clone(), uri, token, body.clone()).await;
            assert_ne!(
                status,
                StatusCode::FORBIDDEN,
                "{token} {method} {uri}: {answer}"
            );
        }
    }
    // A guest still uses the house.
    for uri in [
        "/api/v1/devices",
        "/api/v1/skills",
        "/api/v1/developer/debug",
    ] {
        let (status, answer) = home.send(Method::GET, uri, ADA, None).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{uri}: {answer}");
    }
}

/// A recording is multipart, and the caller is looked at before it is read.
#[tokio::test]
async fn only_a_member_teaches_the_wake_phrase() {
    let home = household().await;
    let take =
        "--x\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nHey goose\r\n--x--\r\n";
    for (token, wanted) in [
        (ADA, StatusCode::FORBIDDEN),
        (TABLET, StatusCode::FORBIDDEN),
        (LIZ, StatusCode::BAD_REQUEST),
    ] {
        let request = Request::post("/api/v1/voice/calibrate")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "multipart/form-data; boundary=x")
            .body(Body::from(take))
            .unwrap();
        let (status, answer) = answered(&home, request).await;
        assert_eq!(status, wanted, "{token}: {answer}");
    }
}

/// Loopback stands in for the home network, as in `home_location_routes.rs`.
#[tokio::test]
async fn a_guests_phone_at_home_does_not_move_the_household() {
    let home = household().await;
    // From the pond's own address the tablet acts as the main member, so that is the guest here.
    home.state
        .settings_repo
        .set_key("primary_profile_id", home.ada.clone())
        .await
        .unwrap();
    let place = || async {
        let settings = home.state.settings_repo.get().await.unwrap();
        settings.weather_location_name
    };
    let before = place().await;
    let fix = json!({"latitude": -0.717, "longitude": 36.431, "accuracy_m": 14.0,
                     "name": "Naivasha", "replace": true});
    for (token, moved) in [(ADA, false), (TABLET, false), (LIZ, true)] {
        let mut request = Request::put("/api/v1/location/device")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(fix.to_string()))
            .unwrap();
        let peer: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let (status, answer) = answered(&home, request).await;
        if moved {
            assert_eq!(status, StatusCode::OK, "{token}: {answer}");
            assert_eq!(place().await, "Naivasha");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {answer}");
            assert_eq!(answer["owners"], json!(["Jerry"]), "{answer}");
            assert_eq!(place().await, before);
        }
    }
}

async fn from(home: &Household, peer: &str, token: &str, uri: &str) -> (StatusCode, Value) {
    let mut request = Request::get(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let peer: std::net::SocketAddr = peer.parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    answered(home, request).await
}

async fn answered(home: &Household, request: Request<Body>) -> (StatusCode, Value) {
    let answer = home.router.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// The dashboard on the pond itself sends no member of its own, so it acts as the main one. Deleting
/// that member empties the setting; the screen keeps the owner's permissions, but is nobody, so it
/// reads no member's preferences. A guest's own phone stays a guest's wherever it asks from.
#[tokio::test]
async fn the_ponds_own_screen_reads_the_logs_and_another_computer_does_not() {
    let home = household().await;
    let (here, there) = ("127.0.0.1:50000", "192.168.1.20:50000");
    let jerrys = format!("/api/v1/profiles/{}", home.jerry);
    for primary in [home.jerry.clone(), String::new()] {
        let set = !primary.is_empty();
        home.state
            .settings_repo
            .set_key("primary_profile_id", primary)
            .await
            .unwrap();
        for uri in ["/api/v1/logs", "/api/v1/secrets"] {
            let (own, _) = from(&home, here, TABLET, uri).await;
            assert_ne!(own, StatusCode::FORBIDDEN, "{uri}, primary set: {set}");
            let (other, _) = from(&home, there, TABLET, uri).await;
            assert_eq!(other, StatusCode::FORBIDDEN, "{uri}, primary set: {set}");
            let (guest, _) = from(&home, here, ADA, uri).await;
            assert_eq!(guest, StatusCode::FORBIDDEN, "{uri}, primary set: {set}");
        }
        let (status, seen) = from(&home, here, TABLET, &jerrys).await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        assert_eq!(seen.get("preferences").is_some(), set, "{seen}");
    }
}

#[tokio::test]
async fn a_phone_linked_to_nobody_is_the_owner_in_a_household_of_one() {
    let home = household().await;
    for id in [&home.liz, &home.ada] {
        home.state.profile_repo.delete(id).await.unwrap();
    }
    let (status, answer) = home.send(Method::GET, "/api/v1/logs", TABLET, None).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

async fn remembered(home: &Household, token: &str, body: Value) -> String {
    let (status, saved) = home
        .send(Method::POST, "/api/v1/memories", token, Some(body))
        .await;
    assert!(status.is_success(), "{status}: {saved}");
    saved["id"].as_str().expect("an id").to_owned()
}

#[tokio::test]
async fn a_member_deletes_their_own_memory_and_only_the_owner_a_shared_one() {
    let home = household_with(|state| {
        state.memory_repo = std::sync::Arc::new(
            pond_infra::sqlite_memory::SqliteMemoryRepository::new(state.db.system.clone()),
        );
    })
    .await;
    let shared = json!({"content": "The gate code changes on Mondays", "shared": true});
    let shared = remembered(&home, LIZ, shared).await;
    let own = remembered(&home, LIZ, json!({"content": "Liz likes tea"})).await;

    let uri = format!("/api/v1/memories/{shared}");
    let (status, answer) = home.send(Method::DELETE, &uri, LIZ, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["owners"], json!(["Jerry"]));

    let own_uri = format!("/api/v1/memories/{own}");
    let (status, answer) = home.send(Method::DELETE, &own_uri, JERRY, None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "Liz's reads as missing: {answer}"
    );
    let (status, answer) = home.send(Method::DELETE, &own_uri, LIZ, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");

    let (status, answer) = home.send(Method::DELETE, &uri, JERRY, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
}

#[tokio::test]
async fn a_visitor_is_not_shown_what_the_household_remembers() {
    let home = household_with(|state| {
        state.memory_repo = std::sync::Arc::new(
            pond_infra::sqlite_memory::SqliteMemoryRepository::new(state.db.system.clone()),
        );
    })
    .await;
    let shared = json!({"content": "The gate code changes on Mondays", "shared": true});
    let shared = remembered(&home, LIZ, shared).await;
    let own = remembered(&home, ADA, json!({"content": "Ada likes tea"})).await;

    for (token, theirs) in [
        (JERRY, vec![&shared]),
        (LIZ, vec![&shared]),
        (ADA, vec![&own]),
        (TABLET, vec![]),
    ] {
        let (status, listed) = home
            .send(Method::GET, "/api/v1/memories", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{token}: {listed}");
        let ids: Vec<&str> = listed
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert_eq!(ids, theirs, "{token}");
    }
    // Nor changed by its id: to a visitor there is no such memory.
    let uri = format!("/api/v1/memories/{shared}");
    for token in [ADA, TABLET] {
        for (method, body) in [
            (Method::PUT, Some(json!({"content": "Nothing"}))),
            (Method::DELETE, None),
        ] {
            let (status, answer) = home.send(method.clone(), &uri, token, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token} {method}: {answer}");
        }
    }
    let (status, answer) = home.send(Method::DELETE, &uri, JERRY, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "it was kept: {answer}");
}

#[tokio::test]
async fn the_figures_of_a_members_conversation_are_theirs() {
    let home = household().await;
    let storage = &home.state.session_storage;
    storage.create_session("liz-chat".into()).await.unwrap();
    let identity = SessionIdentity {
        profile_id: Some(home.liz.clone()),
        source: IdentificationSource::PairedDevice,
        confidence: None,
    };
    storage
        .set_session_identity("liz-chat", &identity)
        .await
        .unwrap();

    for path in ["turns", "summary"] {
        let uri = format!("/api/v1/telemetry/{path}?session_id=liz-chat");
        for token in [JERRY, ADA, TABLET] {
            let (status, answer) = home.send(Method::GET, &uri, token, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token} {path}: {answer}");
        }
        let (status, answer) = home.send(Method::GET, &uri, LIZ, None).await;
        assert_ne!(status, StatusCode::NOT_FOUND, "{path}: {answer}");
    }
}
