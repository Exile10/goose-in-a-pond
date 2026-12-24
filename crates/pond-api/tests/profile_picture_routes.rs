//! A member's picture over HTTP: who may change it, what is kept of what was sent, and that it
//! goes with the member.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use base64::Engine as _;
use pond_api::build_router;
use pond_core::security::ports::handshake::{
    Handshake, HandshakeRequest, HandshakeResponse, TokenCaller,
};
use pond_core::user_data::domain::profile::CreateProfileRequest;
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_core::user_data::ports::device_registry::RegisterDeviceRequest;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Each phone's token and device.
struct Phones(HashMap<&'static str, String>);

#[async_trait]
impl Handshake for Phones {
    async fn revoke_device(&self, _: &str) -> Result<u64> {
        Ok(0)
    }
    async fn handshake(&self, _: HandshakeRequest) -> Result<HandshakeResponse> {
        anyhow::bail!("pairing is not used by this fixture")
    }
    async fn validate_token(&self, token: &str) -> Result<bool> {
        Ok(self.0.contains_key(token))
    }
    async fn caller_for_token(&self, token: &str) -> Result<Option<TokenCaller>> {
        Ok(self.0.get(token).map(|device| TokenCaller {
            client_id: device.clone(),
            device_id: device.clone(),
        }))
    }
    async fn revoke_token(&self, _: &str) -> Result<()> {
        anyhow::bail!("revocation is not used by this fixture")
    }
}

struct Pond {
    router: axum::Router,
    /// Amina's id; she is the owner.
    amina: String,
    otieno: String,
    _dir: tempfile::TempDir,
}

/// Amina, the owner, and Otieno, each with a phone, and a phone linked to nobody.
async fn pond() -> Pond {
    let built = pond_api::test_support::app_state().await;
    let mut state = built.state;
    state.skip_onboarding = true;
    let attribution = SqliteDeviceAttribution::new(state.db.system.clone());

    let mut phones = HashMap::new();
    let mut members = Vec::new();
    for (token, name) in [
        ("amina", Some("Amina")),
        ("otieno", Some("Otieno")),
        ("nobody", None),
    ] {
        let device = state
            .device_registry
            .register(RegisterDeviceRequest {
                id: None,
                name: format!("{token}'s phone"),
                device_type: "gotg".into(),
                hostname: None,
                capabilities: vec![],
                room_id: None,
            })
            .await
            .unwrap()
            .id;
        if let Some(name) = name {
            let member = state
                .profile_repo
                .create(CreateProfileRequest {
                    display_name: name.into(),
                    avatar_emoji: "duck".into(),
                })
                .await
                .unwrap()
                .id;
            attribution
                .set_device_profile(&device, Some(&member))
                .await
                .unwrap();
            members.push(member);
        }
        phones.insert(token, device);
    }
    state.handshake = Arc::new(Phones(phones));
    let router = build_router(
        Arc::new(state),
        std::path::PathBuf::from("pond-desktop/dist"),
    );
    let otieno = members.pop().unwrap();
    let amina = members.pop().unwrap();
    Pond {
        router,
        amina,
        otieno,
        _dir: built.dir,
    }
}

async fn call(
    pond: &Pond,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Bytes) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    let response = pond.router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes)
}

async fn read_json(pond: &Pond, token: &str, uri: &str) -> Value {
    let (status, _, bytes) = call(pond, token, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}");
    serde_json::from_slice(&bytes).unwrap()
}

fn path(member: &str) -> String {
    format!("/api/v1/profiles/{member}/picture")
}

/// A one-colour PNG, as a phone would send it.
fn photo(colour: [u8; 3]) -> Option<Value> {
    let mut png = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(80, 60, image::Rgb(colour))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    Some(json!({
        "image": base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    }))
}

#[tokio::test]
async fn a_picture_is_drawn_by_everyone_and_changes_its_version() {
    let p = pond().await;
    let mine = path(&p.otieno);
    let (status, ..) = call(&p, "amina", Method::GET, &mine, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, first) = call(&p, "otieno", Method::PUT, &mine, photo([200, 0, 0])).await;
    assert_eq!(status, StatusCode::OK);
    let first: Value = serde_json::from_slice(&first).unwrap();
    let first = first["picture"].as_str().unwrap().to_string();

    let (status, headers, jpeg) = call(&p, "amina", Method::GET, &mine, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
    let drawn = image::load_from_memory(&jpeg).unwrap();
    assert_eq!((drawn.width(), drawn.height()), (512, 512));

    let listed = read_json(&p, "amina", "/api/v1/profiles").await;
    let picture_of = |id: &str| {
        listed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["id"] == id)
            .unwrap()["picture"]
            .clone()
    };
    assert_eq!(picture_of(&p.otieno), first);
    assert!(picture_of(&p.amina).is_null());
    let own = read_json(&p, "otieno", "/api/v1/devices/self").await;
    assert_eq!(own["profile"]["picture"], first);

    let (status, _, second) = call(&p, "otieno", Method::PUT, &mine, photo([0, 0, 200])).await;
    assert_eq!(status, StatusCode::OK);
    let second: Value = serde_json::from_slice(&second).unwrap();
    assert_ne!(second["picture"], first);
}

#[tokio::test]
async fn only_the_member_and_the_owner_change_a_picture() {
    let p = pond().await;
    let refused = [
        ("otieno", path(&p.amina)),
        ("nobody", path(&p.amina)),
        ("nobody", path(&p.otieno)),
    ];
    for (token, uri) in &refused {
        for (method, body) in [(Method::PUT, photo([1, 2, 3])), (Method::DELETE, None)] {
            let (status, ..) = call(&p, token, method.clone(), uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{token} {method} {uri}");
        }
    }

    // The owner sets it, and the member takes it down.
    let theirs = path(&p.otieno);
    let (status, ..) = call(&p, "amina", Method::PUT, &theirs, photo([9, 9, 9])).await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = call(&p, "otieno", Method::DELETE, &theirs, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = call(&p, "otieno", Method::GET, &theirs, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn what_cannot_be_drawn_is_refused_and_the_picture_stays() {
    let p = pond().await;
    let mine = path(&p.amina);
    let (status, ..) = call(&p, "amina", Method::PUT, &mine, photo([5, 5, 5])).await;
    assert_eq!(status, StatusCode::OK);

    let svg = base64::engine::general_purpose::STANDARD.encode("<svg onload=alert(1)>");
    for (sent, expected) in [
        (json!({ "image": svg }), StatusCode::UNPROCESSABLE_ENTITY),
        (
            json!({ "image": "not base64" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!({}), StatusCode::BAD_REQUEST),
        (
            json!({ "image": "A".repeat(6 * 1024 * 1024) }),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let (status, ..) = call(&p, "amina", Method::PUT, &mine, Some(sent)).await;
        assert_eq!(status, expected);
    }
    let (status, ..) = call(&p, "amina", Method::PUT, &path("nobody"), photo([5, 5, 5])).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, ..) = call(&p, "amina", Method::GET, &mine, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_removed_member_leaves_no_picture() {
    let p = pond().await;
    let theirs = path(&p.otieno);
    let (status, ..) = call(&p, "otieno", Method::PUT, &theirs, photo([7, 7, 7])).await;
    assert_eq!(status, StatusCode::OK);
    let uri = format!("/api/v1/profiles/{}", p.otieno);
    let (status, ..) = call(&p, "amina", Method::DELETE, &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = call(&p, "amina", Method::GET, &theirs, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
