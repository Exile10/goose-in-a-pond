//! What belongs to one member is changed by them or the owner: their conversations, face, voice
//! and preferences. Jerry is the owner, Liz a member, Ada a guest, and the tablet nobody's.

#[path = "support/household.rs"]
mod support;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use pond_core::models::domain::message::ChatMessage;
use pond_core::user_data::domain::session::{
    IdentificationSource, SessionIdentity, SessionMessage, SessionSurface,
};
use serde_json::{json, Value};
use support::{household, Household, ADA, JERRY, LIZ, TABLET};
use tower::ServiceExt;

/// Liz's conversation, identified the way `source` says, started on `device`.
async fn lizs_chat(home: &Household, source: IdentificationSource, device: Option<&str>) {
    let storage = &home.state.session_storage;
    storage.create_session("liz-chat".into()).await.unwrap();
    storage
        .mark_surface("liz-chat", SessionSurface::Phone, device)
        .await
        .unwrap();
    storage
        .add_message(
            "liz-chat".into(),
            SessionMessage::new(
                "m1".into(),
                "liz-chat".into(),
                // An answer, since only one can be voted on.
                ChatMessage::assistant("your biopsy results are in"),
            ),
        )
        .await
        .unwrap();
    storage
        .set_session_identity(
            "liz-chat",
            &SessionIdentity {
                profile_id: Some(home.liz.clone()),
                source,
                confidence: None,
            },
        )
        .await
        .unwrap();
}

async fn device_of(home: &Household, name: &str) -> String {
    let devices = home.state.device_registry.list_devices().await.unwrap();
    devices.into_iter().find(|d| d.name == name).unwrap().id
}

/// Every route that changes a conversation, or says whose it is.
fn session_changes(home: &Household) -> Vec<(Method, &'static str, Option<Value>)> {
    vec![
        (Method::PATCH, "", Some(json!({"title": "taken"}))),
        (Method::POST, "/compact", None),
        (Method::POST, "/retitle", None),
        (
            Method::PUT,
            "/messages/m1/feedback",
            Some(json!({"liked": true})),
        ),
        (Method::GET, "/user", None),
        (Method::PUT, "/user", Some(json!({"profile_id": home.ada}))),
        (Method::DELETE, "/user", None),
        (Method::DELETE, "/messages/m1", None),
    ]
}

#[tokio::test]
async fn nobody_else_changes_a_members_conversation() {
    let home = household().await;
    lizs_chat(&home, IdentificationSource::PairedDevice, None).await;

    for token in [JERRY, ADA, TABLET] {
        for (method, path, body) in session_changes(&home) {
            let uri = format!("/api/v1/sessions/liz-chat{path}");
            let (status, answer) = home.send(method.clone(), &uri, token, body).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{token} {method} {path}: {answer}"
            );
        }
    }
    let kept = home.state.session_storage.get_session("liz-chat").await;
    let kept = kept.unwrap();
    assert_eq!(kept.profile_id.as_deref(), Some(home.liz.as_str()));
    assert_ne!(kept.title.as_deref(), Some("taken"));
    let messages = home
        .state
        .session_storage
        .get_recent_messages("liz-chat", 5)
        .await
        .unwrap();
    assert_eq!(messages.len(), 1, "her message is still there");

    let uri = "/api/v1/sessions/liz-chat";
    let title = Some(json!({"title": "Results"}));
    let (status, answer) = home.send(Method::PATCH, uri, LIZ, title).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = home
        .send(Method::DELETE, &format!("{uri}/messages/m1"), LIZ, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
}

/// A shared screen a face identified goes on with that conversation, and can't give it away.
#[tokio::test]
async fn a_shared_screen_keeps_its_own_conversation_and_cannot_release_it() {
    let home = household().await;
    let tablet = device_of(&home, "Kitchen tablet").await;
    lizs_chat(&home, IdentificationSource::Face, Some(&tablet)).await;
    let uri = "/api/v1/sessions/liz-chat";

    let vote = Some(json!({"liked": true}));
    let (status, answer) = home
        .send(
            Method::PUT,
            &format!("{uri}/messages/m1/feedback"),
            TABLET,
            vote,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    let votes = home
        .state
        .session_storage
        .votes_by("liz-chat", &home.liz)
        .await;
    assert!(votes.unwrap()["m1"], "the screen votes as whom it knows");

    for (method, body) in [
        (Method::DELETE, None),
        (Method::PUT, Some(json!({"profile_id": home.ada}))),
    ] {
        let (status, answer) = home
            .send(method, &format!("{uri}/user"), TABLET, body)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    }
    let (status, _) = home
        .send(Method::GET, &format!("{uri}/messages"), TABLET, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "releasing it opened it");
}

/// The status of a multipart upload naming `profile_id`, optionally from this machine.
async fn upload(home: &Household, uri: &str, token: &str, profile_id: &str) -> StatusCode {
    let part = |name: &str, value: &str| {
        format!("--B\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"f\"\r\n\r\n{value}\r\n")
    };
    let body = format!(
        "{}{}{}--B--\r\n",
        part("image", "x"),
        part("audio", "x"),
        format_args!(
            "--B\r\nContent-Disposition: form-data; name=\"profile_id\"\r\n\r\n{profile_id}\r\n"
        ),
    );
    let request = Request::post(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "multipart/form-data; boundary=B")
        .body(Body::from(body))
        .unwrap();
    home.router.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn a_face_and_a_voice_are_changed_by_their_member_or_the_owner() {
    let home = household().await;
    let liz = home.liz.clone();
    let changes = [
        (
            Method::DELETE,
            format!("/api/v1/users/{liz}/biometrics"),
            None,
        ),
        (Method::DELETE, format!("/api/v1/voice/prints/{liz}"), None),
        (Method::DELETE, format!("/api/v1/faces/profile/{liz}"), None),
        (
            Method::PUT,
            format!("/api/v1/faces/profile/{liz}/threshold"),
            Some(json!({"threshold": 0.5})),
        ),
        (
            Method::DELETE,
            format!("/api/v1/faces/profile/{liz}/threshold"),
            None,
        ),
        (
            Method::POST,
            "/api/v1/faces/register-from-camera".to_string(),
            Some(json!({"profile_id": liz})),
        ),
    ];
    for (method, uri, body) in &changes {
        for (token, refused) in [(ADA, true), (TABLET, true), (LIZ, false), (JERRY, false)] {
            let (status, answer) = home.send(method.clone(), uri, token, body.clone()).await;
            let named_owner = answer["owners"] == json!(["Jerry"]);
            assert_eq!(
                status == StatusCode::FORBIDDEN && named_owner,
                refused,
                "{token} {method} {uri}: {status} {answer}"
            );
        }
    }
    for uri in ["/api/v1/faces/register", "/api/v1/voice/takes"] {
        for (token, refused) in [(ADA, true), (TABLET, true), (LIZ, false), (JERRY, false)] {
            let status = upload(&home, uri, token, &liz).await;
            assert_eq!(
                status == StatusCode::FORBIDDEN,
                refused,
                "{token} {uri}: {status}"
            );
        }
    }
}

#[tokio::test]
async fn preferences_are_seen_and_changed_by_their_member_or_the_owner() {
    let home = household().await;
    let uri = format!("/api/v1/profiles/{}", home.liz);
    let birthday = |day: &str| Some(json!({"preferences": {"birthday": day}}));
    let (status, answer) = home
        .send(Method::PATCH, &uri, LIZ, birthday("1990-04-02"))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    for token in [ADA, TABLET] {
        let (status, answer) = home
            .send(Method::PATCH, &uri, token, birthday("1900-01-01"))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {answer}");
    }
    for (token, sees) in [(LIZ, true), (JERRY, true), (ADA, false), (TABLET, false)] {
        let (status, one) = home.send(Method::GET, &uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{one}");
        let (status, all) = home
            .send(Method::GET, "/api/v1/profiles", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{all}");
        let listed = all["profiles"].as_array().unwrap();
        let listed = listed.iter().find(|p| p["id"] == json!(home.liz)).unwrap();
        for seen in [&one, listed] {
            assert_eq!(seen["display_name"], "Liz", "{token} still sees who she is");
            let day = seen["preferences"]["birthday"].as_str();
            assert_eq!(day, sees.then_some("1990-04-02"), "{token}: {seen}");
        }
    }
}

/// The pond's own screen acts for the main member; the same token from elsewhere does not.
#[tokio::test]
async fn the_ponds_own_screen_manages_the_household() {
    let home = household().await;
    let status_from = |ip: [u8; 4]| {
        let mut request = Request::delete(format!("/api/v1/voice/prints/{}", home.liz))
            .header("Authorization", format!("Bearer {TABLET}"))
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::from((ip, 40000))));
        home.router.clone().oneshot(request)
    };
    let here = status_from([127, 0, 0, 1]).await.unwrap().status();
    assert_eq!(here, StatusCode::NO_CONTENT);
    let elsewhere = status_from([192, 168, 1, 20]).await.unwrap().status();
    assert_eq!(elsewhere, StatusCode::FORBIDDEN);
}
