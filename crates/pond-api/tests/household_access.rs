//! Who may change the household: its owner is the pairing lock's main member, and only they
//! change roles, the primary member and the household's members.

#[path = "support/household.rs"]
mod household;

use axum::http::{Method, StatusCode};
use household::{household, household_with, Household, ADA, JERRY, LIZ, TABLET};
use pond_core::user_data::domain::profile::Role;
use serde_json::json;

#[tokio::test]
async fn a_member_cannot_make_themselves_the_owner_through_settings() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::PUT,
            "/api/v1/settings",
            LIZ,
            Some(json!({"primary_profile_id": h.liz})),
        )
        .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(h.role_of(&h.liz).await, Role::Member);
    assert_eq!(h.role_of(&h.jerry).await, Role::Owner);
}

#[tokio::test]
async fn naming_the_primary_member_names_no_owner() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::PUT,
            "/api/v1/settings",
            JERRY,
            Some(json!({"primary_profile_id": h.liz})),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.role_of(&h.liz).await, Role::Member);
    assert_eq!(h.role_of(&h.jerry).await, Role::Owner);
}

#[tokio::test]
async fn resaving_the_same_primary_member_is_any_members_to_do() {
    let h = household().await;
    let same = || Some(json!({"primary_profile_id": h.jerry}));

    let (status, body) = h.send(Method::PUT, "/api/v1/settings", LIZ, same()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for token in [ADA, TABLET] {
        let (status, body) = h.send(Method::PUT, "/api/v1/settings", token, same()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {body}");
        assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
    }
}

/// The household with nobody named as its main member, in settings or in the pairing lock.
async fn with_no_main_member() -> Household {
    let h = household().await;
    let settings = &h.state.settings_repo;
    settings
        .set_key("primary_profile_id", String::new())
        .await
        .unwrap();
    sqlx::query("UPDATE pairing_lock SET owner_profile_id = NULL")
        .execute(&h.state.db.system)
        .await
        .unwrap();
    assert_eq!(h.main_member().await, None);
    h
}

async fn name_main_member(h: &Household, token: &str, id: &str) -> (StatusCode, serde_json::Value) {
    let body = Some(json!({"primary_profile_id": id}));
    h.send(Method::PUT, "/api/v1/settings", token, body).await
}

#[tokio::test]
async fn only_the_owner_names_the_first_main_member_once_there_is_an_owner() {
    let h = with_no_main_member().await;
    for (token, id) in [(LIZ, &h.liz), (ADA, &h.ada), (TABLET, &h.liz)] {
        let (status, body) = name_main_member(&h, token, id).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {body}");
        assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
    }
    let (status, body) = name_main_member(&h, JERRY, &h.jerry).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Or a household whose main member was deleted could never name another.
#[tokio::test]
async fn the_ponds_own_screen_still_names_the_first_main_member() {
    use tower::ServiceExt;
    let h = with_no_main_member().await;
    let mut request = axum::http::Request::put("/api/v1/settings")
        .header("Authorization", format!("Bearer {TABLET}"))
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(
            json!({"primary_profile_id": h.jerry}).to_string(),
        ))
        .unwrap();
    let here: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(here));
    let answer = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
}

#[tokio::test]
async fn with_no_owner_yet_a_member_names_the_first_main_member() {
    let h = with_no_main_member().await;
    let profiles = &h.state.profile_repo;
    profiles
        .set_role(&h.jerry, Role::Member, None)
        .await
        .unwrap();
    let (status, body) = name_main_member(&h, LIZ, &h.liz).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_shared_devices_row_is_a_members_to_change_and_a_phones_is_its_own() {
    use pond_core::user_data::ports::device_registry::RegisterDeviceRequest;
    let h = household().await;
    let registry = &h.state.device_registry;
    let lamp = RegisterDeviceRequest {
        id: Some("matter-7".into()),
        name: "Bedroom lamp".into(),
        device_type: "matter_light".into(),
        hostname: None,
        capabilities: vec![],
        room_id: None,
    };
    registry.register(lamp).await.unwrap();
    let rename = |name: &str| Some(json!({"name": name}));

    // A room says which guests may use a device, so a guest does not choose it.
    let lamp = "/api/v1/devices/matter-7";
    for token in [ADA, TABLET] {
        let (status, body) = h.send(Method::PUT, lamp, token, rename("Mine")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}: {body}");
        assert_eq!(body["owners"], json!(["Jerry"]), "{body}");
    }
    let row = registry.get_device("matter-7").await.unwrap().unwrap();
    assert_eq!(row.name, "Bedroom lamp");
    for token in [LIZ, JERRY] {
        let (status, body) = h.send(Method::PUT, lamp, token, rename("Lamp")).await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
    }

    let devices = registry.list_devices().await.unwrap();
    for (token, own) in [
        (ADA, "Ada's phone"),
        (LIZ, "Liz's phone"),
        (TABLET, "Kitchen tablet"),
    ] {
        for device in devices.iter().filter(|d| d.device_type == "gotg") {
            let uri = format!("/api/v1/devices/{}", device.id);
            let (status, body) = h.send(Method::PUT, &uri, token, rename(&device.name)).await;
            if device.name == own {
                assert_eq!(status, StatusCode::OK, "{token} {own}: {body}");
            } else {
                assert_eq!(status, StatusCode::FORBIDDEN, "{token} {}", device.name);
                assert_eq!(body["error"], "device_not_yours", "{body}");
            }
        }
    }
}

#[tokio::test]
async fn handing_the_main_members_seat_on_hands_the_owner_role_with_it() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::PUT,
            "/api/v1/pairing/owner",
            JERRY,
            Some(json!({"profile_id": h.liz})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(h.role_of(&h.liz).await, Role::Owner);
    assert_eq!(h.role_of(&h.jerry).await, Role::Member);
    let (status, _) = h
        .send(
            Method::PUT,
            &format!("/api/v1/profiles/{}/role", h.ada),
            JERRY,
            Some(json!({"role": "member"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the old owner manages no roles"
    );
    let (status, body) = h
        .send(
            Method::PUT,
            &format!("/api/v1/profiles/{}/role", h.ada),
            LIZ,
            Some(json!({"role": "member"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn naming_another_owner_hands_the_main_members_seat_on() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::PUT,
            &format!("/api/v1/profiles/{}/role", h.liz),
            JERRY,
            Some(json!({"role": "owner"})),
        )
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "owner", "{body}");
    assert_eq!(h.main_member().await.as_deref(), Some(h.liz.as_str()));
    assert_eq!(
        h.role_of(&h.jerry).await,
        Role::Member,
        "one owner, never two"
    );
}

#[tokio::test]
async fn the_owners_own_role_changes_only_by_handing_it_on() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::PUT,
            &format!("/api/v1/profiles/{}/role", h.jerry),
            JERRY,
            Some(json!({"role": "member"})),
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(h.role_of(&h.jerry).await, Role::Owner);
}

#[tokio::test]
async fn a_stale_owner_role_grants_nothing_once_the_seat_has_moved() {
    let h = household().await;
    h.state
        .handshake
        .set_pairing_owner(&h.liz, true)
        .await
        .unwrap();

    let (status, body) = h
        .send(
            Method::PUT,
            &format!("/api/v1/profiles/{}/role", h.ada),
            JERRY,
            Some(json!({"role": "member"})),
        )
        .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn only_the_owner_removes_a_member() {
    let h = household().await;
    let delete = |id: &str| format!("/api/v1/profiles/{id}");

    let (status, body) = h.send(Method::DELETE, &delete(&h.liz), ADA, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a guest: {body}");
    let (status, body) = h.send(Method::DELETE, &delete(&h.ada), LIZ, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a member: {body}");
    assert_eq!(h.role_of(&h.liz).await, Role::Member, "Liz is still here");
    assert_eq!(h.role_of(&h.ada).await, Role::Guest, "Ada is still here");

    let (status, body) = h.send(Method::DELETE, &delete(&h.ada), JERRY, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_owner_is_not_removed_until_the_seat_is_handed_on() {
    let h = household().await;

    let (status, body) = h
        .send(
            Method::DELETE,
            &format!("/api/v1/profiles/{}", h.jerry),
            JERRY,
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(h.role_of(&h.jerry).await, Role::Owner);
}

/// A connector that is a setting is switched through the settings route, by whoever asked.
#[tokio::test]
async fn a_guest_switches_no_connector_that_is_a_setting_of_the_home() {
    let h = household().await;
    for (token, wanted) in [(ADA, StatusCode::FORBIDDEN), (LIZ, StatusCode::OK)] {
        for action in ["connect", "disconnect"] {
            let uri = format!("/api/v1/me/connectors/weather/{action}");
            let (status, body) = h.send(Method::POST, &uri, token, None).await;
            assert_eq!(status, wanted, "{token} {action}: {body}");
        }
    }
}

/// Their handlers are called past the list that keeps a guest from the routes themselves.
#[tokio::test]
async fn a_guest_connects_and_disconnects_nothing_the_whole_home_shares() {
    use pond_core::security::ports::secret::SecretRepository;
    use pond_core::user_data::services::oauth_providers::builtin_oauth_providers;
    use pond_infra::file_secret_repository::FileSecretRepository;
    use std::sync::Arc;

    let store = tempfile::tempdir().unwrap();
    let kept: Arc<dyn SecretRepository> =
        Arc::new(FileSecretRepository::new(store.path()).unwrap());
    let providers = builtin_oauth_providers();
    let spotify = providers.iter().find(|p| p.id == "spotify").unwrap();
    let key = &spotify.token_key;
    kept.set(key, "the home's own").await.unwrap();
    let h = household_with(|state| state.secret_repo = Some(kept.clone())).await;

    for token in [ADA, LIZ] {
        for id in ["spotify", "web_search", "mcp:anything"] {
            for action in ["connect", "disconnect"] {
                let uri = format!("/api/v1/me/connectors/{id}/{action}");
                let (status, body) = h.send(Method::POST, &uri, token, None).await;
                let refused = status == StatusCode::FORBIDDEN;
                assert_eq!(refused, token == ADA, "{token} {uri}: {status} {body}");
            }
        }
        let signed_in = kept.get(key).await.unwrap().is_some();
        assert_eq!(signed_in, token == ADA, "after {token}");
    }
}

/// The address of a camera can carry its login, which would let a guest open it themselves; the
/// address alone says where on the network it is.
#[tokio::test]
async fn a_guest_reads_no_camera_address_and_a_form_keeps_its_login() {
    const STORED: &str = "rtsp://user:pass@10.0.0.9/live";
    const SHOWN: &str = "rtsp://***@10.0.0.9/live";
    let h = household().await;
    let settings = &h.state.settings_repo;
    settings
        .set_key("vision_camera_url", STORED.into())
        .await
        .unwrap();

    for (token, address) in [(JERRY, STORED), (LIZ, STORED), (ADA, ""), (TABLET, "")] {
        let (status, body) = h.send(Method::GET, "/api/v1/settings", token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
        assert_eq!(body["vision_camera_url"], address, "{token}");
    }

    // A form that was shown the short address sends it back with the rest of the page.
    for (sent, kept) in [
        (SHOWN, STORED),
        ("rtsp://10.0.0.7/live", "rtsp://10.0.0.7/live"),
    ] {
        let body = Some(json!({"vision_camera_url": sent}));
        let (status, body) = h.send(Method::PUT, "/api/v1/settings", LIZ, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(settings.get().await.unwrap().vision_camera_url, kept);
    }

    // One that was edited while its login was hidden would be saved without it.
    settings
        .set_key("vision_camera_url", STORED.into())
        .await
        .unwrap();
    let body = Some(json!({"vision_camera_url": "rtsp://***@10.0.0.9/other"}));
    let (status, body) = h.send(Method::PUT, "/api/v1/settings", LIZ, body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["field"], "vision_camera_url");
    assert_eq!(settings.get().await.unwrap().vision_camera_url, STORED);
    let starred = "rtsp://ann:a***b@10.0.0.9/live";
    let body = Some(json!({"vision_camera_url": starred}));
    let (status, body) = h.send(Method::PUT, "/api/v1/settings", LIZ, body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The doorstep microphone and the cameras beside the main one have logins of their own.
#[tokio::test]
async fn a_guest_reads_no_extra_cameras_login_and_no_form_loses_one() {
    let h = household().await;
    let camera = |id: &str, login: &str| {
        json!({
            "id": id,
            "url": format!("rtsp://{login}@10.0.0.9/live"),
            "audio_url": format!("rtsp://{login}@10.0.0.9/ear"),
            "listen_for_deliveries": false,
        })
    };
    let cameras = json!([camera("gate", "ann:duck"), camera("shed", "bob:goose")]);
    let shown = json!([camera("gate", "***"), camera("shed", "***")]);
    let stored = json!({
        "vision_audio_url": "http://ann:duck@10.0.0.8/mic.wav",
        "vision_extra_cameras": cameras,
    });
    let (status, body) = h
        .send(Method::PUT, "/api/v1/settings", JERRY, Some(stored))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let none = json!([]);
    for (token, cameras, ear) in [
        (LIZ, &cameras, "http://ann:duck@10.0.0.8/mic.wav"),
        (ADA, &none, ""),
        (TABLET, &none, ""),
    ] {
        let (status, body) = h.send(Method::GET, "/api/v1/settings", token, None).await;
        assert_eq!(status, StatusCode::OK, "{token}: {body}");
        assert_eq!(&body["vision_extra_cameras"], cameras, "{token}");
        assert_eq!(body["vision_audio_url"], ear, "{token}");
    }

    let kept = || async {
        let settings = h.state.settings_repo.get().await.unwrap();
        json!(settings.vision_extra_cameras)
    };
    // Each keeps its own, though both are shown alike; and no form may guess whose a new one is.
    let guessed = json!([camera("gate", "***"), camera("barn", "***")]);
    for uri in ["/api/v1/settings", "/api/v1/vision/config"] {
        let body = Some(json!({"vision_extra_cameras": shown}));
        let (status, body) = h.send(Method::PUT, uri, LIZ, body).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(kept().await, cameras, "{uri}");

        let body = Some(json!({"vision_extra_cameras": guessed}));
        let (status, body) = h.send(Method::PUT, uri, LIZ, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}: {body}");
        assert_eq!(body["field"], "vision_extra_cameras");
        assert_eq!(kept().await, cameras, "{uri}");
    }

    // What the camera page is shown leaves each audio address out; sent back, it is kept.
    let uri = "/api/v1/vision/config";
    let (_, page) = h.send(Method::GET, uri, LIZ, None).await;
    let list = &page["vision_extra_cameras"];
    assert_eq!(list[0]["audio_url_set"], true, "{list}");
    let body = Some(json!({"vision_extra_cameras": list}));
    let (status, body) = h.send(Method::PUT, uri, LIZ, body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(kept().await, cameras);

    // A camera given another name is still the only one with that login.
    let one = json!({"vision_extra_cameras": [camera("gate", "ann:duck")]});
    h.send(Method::PUT, "/api/v1/settings", LIZ, Some(one))
        .await;
    let renamed = json!({"vision_extra_cameras": [camera("door", "***")]});
    let (status, body) = h
        .send(Method::PUT, "/api/v1/settings", LIZ, Some(renamed))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(kept().await, json!([camera("door", "ann:duck")]));
}
