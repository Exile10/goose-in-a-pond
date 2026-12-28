//! Camera consent and the camera image token, through the real router and auth middleware.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use futures::StreamExt;
use pond_adapters_vision::{LiveCameraRegistry, VisionState};
use pond_api::test_support::{pair_phone, TestState, TEST_SPKI_PIN};
use pond_core::security::ports::handshake::Handshake;
use pond_core::user_data::domain::face_recognition::{
    BoundingBox, FaceEmbedding, FaceIdentification,
};
use pond_core::user_data::ports::face_recognition::{FaceRecognition, PairwiseSimilarity};
use pond_core::user_data::services::face_recognition_slot::{
    FaceModelsProgress, FaceRecognitionSlot,
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let body = match body {
        Some(v) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    // Refusals are small JSON; a stream that was wrongly opened would not end, so cap the read.
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        axum::body::to_bytes(response.into_body(), 1 << 20),
    )
    .await
    .map(|b| b.unwrap_or_default())
    .unwrap_or_default();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A router over a fresh pond and a paired phone's token.
async fn pond(cameras_enabled: bool) -> (axum::Router, String, tempfile::TempDir) {
    pond_with_faces(cameras_enabled, None).await
}

/// As [`pond`], with the face recognition slot a face build would hold.
async fn pond_with_faces(
    cameras_enabled: bool,
    faces: Option<Arc<FaceRecognitionSlot>>,
) -> (axum::Router, String, tempfile::TempDir) {
    let TestState {
        mut state,
        handshake,
        dir,
    } = pond_api::test_support::app_state().await;
    state.face_recognition = faces;
    state
        .settings_repo
        .set_key("cameras_enabled", cameras_enabled.to_string())
        .await
        .unwrap();
    let lan_ip = pond_api::network::interfaces()
        .unwrap()
        .into_iter()
        .find(pond_api::network::is_lan_interface)
        .map(|i| i.ip())
        .unwrap_or_else(|| std::net::IpAddr::from([127, 0, 0, 1]));
    let companion = pond_api::build_companion_router(Arc::new(state));
    // Pairings are limited per address across the whole process, so each pond pairs from its own.
    static PONDS: AtomicU8 = AtomicU8::new(1);
    let own = Ipv4Addr::new(127, 0, 1, PONDS.fetch_add(1, Ordering::Relaxed));
    let pairing = companion
        .clone()
        .layer(MockConnectInfo(SocketAddr::from((own, 40_000))));
    let router = companion.layer(MockConnectInfo(SocketAddr::new(lan_ip, 40_000)));
    let code = handshake.issue_pairing_code().await.unwrap().code;
    let (status, paired) = pair_phone(&pairing, &code, "vision-phone", TEST_SPKI_PIN).await;
    assert_eq!(status, StatusCode::OK, "{paired}");
    let token = paired["session_token"].as_str().unwrap().to_string();
    (router, token, dir)
}

const IMAGE_AND_STREAM_GETS: &[&str] = &[
    "/api/v1/camera/snapshot",
    "/api/v1/camera/porch/snapshot",
    "/api/v1/camera/stream",
    "/api/v1/camera/porch/stream",
    "/api/v1/camera/events/1/snapshot",
    "/api/v1/vision/events/stream",
];

#[tokio::test]
async fn with_camera_consent_off_no_picture_or_stream_is_served() {
    let (router, token, _dir) = pond(false).await;

    for uri in IMAGE_AND_STREAM_GETS {
        let (status, body) = call(&router, Method::GET, uri, Some(&token), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert_eq!(body["reason"], "cameras_disabled", "{uri}");
    }
    let (status, body) = call(
        &router,
        Method::POST,
        "/api/v1/faces/register-from-camera",
        Some(&token),
        Some(json!({"profile_id": "anyone"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], "cameras_disabled");

    let (status, body) = call(
        &router,
        Method::GET,
        "/api/v1/vision/status",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "consent_off");
    assert_eq!(body["cameras_enabled"], false);
    assert!(body["capture"].is_null(), "nothing captures: {body}");
}

#[tokio::test]
async fn with_consent_on_the_same_routes_answer_for_themselves() {
    let (router, token, _dir) = pond(true).await;

    // No camera is running in a test, so "nothing to show" rather than "forbidden".
    for uri in [
        "/api/v1/camera/porch/snapshot",
        "/api/v1/camera/events/1/snapshot",
    ] {
        let (status, body) = call(&router, Method::GET, uri, Some(&token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    let (status, amina) = call(
        &router,
        Method::POST,
        "/api/v1/profiles",
        Some(&token),
        Some(json!({"display_name": "Amina"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{amina}");
    let (status, body) = call(
        &router,
        Method::POST,
        "/api/v1/faces/register-from-camera",
        Some(&token),
        Some(json!({"profile_id": amina["id"]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "no face build in the test pond: {body}"
    );

    let (status, body) = call(&router, Method::GET, "/api/v1/faces", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["available"], false);
    assert_eq!(body["status"], "not_built");
    assert!(body["people"].is_array());

    let (status, body) = call(&router, Method::GET, "/api/v1/cameras", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let first = &body["cameras"][0];
    assert_eq!(first["live"], false);
    assert!(first["last_frame_at"].is_null());
    assert!(first["snapshot_url"]
        .as_str()
        .unwrap()
        .ends_with("/snapshot"));
}

fn percent_encode_all(token: &str) -> String {
    token.bytes().map(|b| format!("%{b:02X}")).collect()
}

#[tokio::test]
async fn a_query_token_opens_camera_pictures_and_nothing_else() {
    let (router, token, _dir) = pond(true).await;
    let encoded = percent_encode_all(&token);

    let (status, _) = call(
        &router,
        Method::GET,
        &format!("/api/v1/camera/porch/snapshot?token={encoded}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a percent-encoded query token authenticates a camera picture"
    );

    let (status, _) = call(
        &router,
        Method::GET,
        "/api/v1/camera/porch/snapshot?token=not-a-token",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    for uri in ["/api/v1/settings", "/api/v1/faces", "/api/v1/vision/status"] {
        let (status, _) = call(
            &router,
            Method::GET,
            &format!("{uri}?token={token}"),
            None,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{uri} must not take a query token"
        );
    }
}

#[tokio::test]
async fn vision_bus_changes_are_settings_whichever_door_they_come_through() {
    let (router, token, _dir) = pond(true).await;

    let (status, body) = call(
        &router,
        Method::PUT,
        "/api/v1/vision/config",
        Some(&token),
        Some(json!({"min_event_interval_secs": 0, "enabled_event_types": [" Person "]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["min_event_interval_secs"], 1, "clamped");
    assert_eq!(body["vision_event_types"], json!(["person"]));

    let (_, settings) = call(&router, Method::GET, "/api/v1/settings", Some(&token), None).await;
    assert_eq!(settings["vision_event_cooldown_secs"], 1);
    assert_eq!(settings["vision_event_types"], json!(["person"]));

    let (status, saved) = call(
        &router,
        Method::PUT,
        "/api/v1/settings",
        Some(&token),
        Some(json!({"vision_fps": 60, "vision_classifier_confidence": 0.8, "vision_event_types": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["vision_fps"], 30, "stored as the pipeline applies it");

    let (_, config) = call(
        &router,
        Method::GET,
        "/api/v1/vision/config",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(config["classifier_confidence_threshold"], 0.8);
    assert_eq!(config["vision_fps"], 30);
    assert_eq!(
        config["enabled_event_types"],
        json!([]),
        "empty enables every type"
    );
}

#[tokio::test]
async fn vision_status_says_where_each_model_runs() {
    use pond_core::models::domain::acceleration::{self, record_onnx_device, OnnxDevice};
    let (router, token, _dir) = pond(true).await;

    let (status, body) = call(
        &router,
        Method::GET,
        "/api/v1/vision/status",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["faces"]["accelerators"]["embedder"].is_null(),
        "a model this process never loaded has no device: {body}"
    );

    record_onnx_device(acceleration::VISION_CLASSIFIER, OnnxDevice::TensorRt);
    record_onnx_device(acceleration::FACE_DETECTOR, OnnxDevice::Cpu);
    let (_, body) = call(
        &router,
        Method::GET,
        "/api/v1/vision/status",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(body["classifier"]["accelerator"], "tensorrt");
    assert_eq!(body["faces"]["accelerators"]["detector"], "cpu");
}

/// Loaded recognition with nobody enrolled: enough for the routes that only read.
struct NobodyEnrolled;

#[async_trait::async_trait]
impl FaceRecognition for NobodyEnrolled {
    async fn register_face(
        &self,
        _profile_id: &str,
        _image_bytes: &[u8],
        _bbox: Option<BoundingBox>,
    ) -> anyhow::Result<FaceEmbedding> {
        anyhow::bail!("not exercised")
    }
    async fn identify_face(
        &self,
        _image_bytes: &[u8],
        _bbox: Option<BoundingBox>,
    ) -> anyhow::Result<FaceIdentification> {
        anyhow::bail!("not exercised")
    }
    async fn list_embeddings(&self, _profile_id: &str) -> anyhow::Result<Vec<FaceEmbedding>> {
        Ok(Vec::new())
    }
    async fn delete_embeddings(&self, _profile_id: &str) -> anyhow::Result<u64> {
        Ok(0)
    }
    fn match_threshold(&self) -> f32 {
        0.42
    }
    async fn pairwise_similarities(&self) -> anyhow::Result<Vec<PairwiseSimilarity>> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn while_the_face_models_download_face_routes_say_so_and_switch_on_when_they_land() {
    let slot = Arc::new(FaceRecognitionSlot::downloading());
    slot.report_progress(FaceModelsProgress {
        file: "adaface_ir101.onnx".into(),
        downloaded_bytes: 50 * 1_048_576,
        total_bytes: 261 * 1_048_576,
    });
    let (router, token, _dir) = pond_with_faces(true, Some(slot.clone())).await;
    let threshold = "/api/v1/faces/profile/anyone/threshold";

    let (status, body) = call(&router, Method::GET, threshold, Some(&token), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "face_models_downloading", "{body}");
    assert_eq!(body["progress"]["file"], "adaface_ir101.onnx");
    assert_eq!(body["progress"]["downloaded_bytes"], 50 * 1_048_576);
    assert!(body["error"].as_str().is_some_and(|e| !e.is_empty()));

    let (status, body) = call(&router, Method::GET, "/api/v1/faces", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], false);
    assert_eq!(body["status"], "downloading");
    assert_eq!(body["progress"]["total_bytes"], 261 * 1_048_576);

    // The download lands: the same router, with no restart, now serves recognition.
    slot.install(Arc::new(NobodyEnrolled));

    let (status, body) = call(&router, Method::GET, threshold, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&router, Method::GET, "/api/v1/faces", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true);
    assert_eq!(body["status"], "ready");
    assert_eq!(body["default_threshold"].as_f64(), Some(0.42_f32 as f64));
}

#[tokio::test]
async fn a_face_download_that_failed_answers_with_its_reason() {
    let slot = Arc::new(FaceRecognitionSlot::downloading());
    slot.mark_unavailable("No face embedding model could be downloaded.");
    let (router, token, _dir) = pond_with_faces(true, Some(slot)).await;

    let (status, body) = call(
        &router,
        Method::GET,
        "/api/v1/faces/profile/anyone/threshold",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "face_recognition_unavailable", "{body}");
    assert_eq!(
        body["reason"],
        "No face embedding model could be downloaded."
    );
    assert!(body["error"]
        .as_str()
        .is_some_and(|e| e.contains("No face embedding model could be downloaded.")));

    let (status, body) = call(&router, Method::GET, "/api/v1/faces", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "unavailable");
    assert_eq!(
        body["reason"],
        "No face embedding model could be downloaded."
    );
}

/// A pond whose main camera `main` is on USB and whose camera `gate` is on the network.
async fn pond_with_cameras(main: &str, gate: &str) -> (axum::Router, String, tempfile::TempDir) {
    let (router, token, dir) = pond(true).await;
    let (status, saved) = call(
        &router,
        Method::PUT,
        "/api/v1/settings",
        Some(&token),
        Some(json!({
            "vision_enabled": true,
            "vision_camera_id": main,
            "vision_camera_url": format!("/dev/v4l/by-id/usb-{main}-video-index0"),
            "vision_extra_cameras": [{"id": gate, "url": "rtsp://ann:duck@gate.local/live"}],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    (router, token, dir)
}

async fn get(router: &axum::Router, token: &str, uri: &str) -> Value {
    let (status, body) = call(router, Method::GET, uri, Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

#[tokio::test]
async fn each_camera_has_its_own_status_and_an_older_phone_reads_words_it_knows() {
    let (router, token, _dir) = pond_with_cameras("status-main", "status-gate").await;
    let registry = LiveCameraRegistry::global();
    registry.update_camera("status-main", |s| {
        s.state = VisionState::Disconnected;
        s.last_error = Some("the camera is not plugged in".into());
    });
    registry.update_frame("status-gate", Arc::new(vec![1]));

    let body = get(&router, &token, "/api/v1/vision/status").await;
    assert_eq!(body["state"], "reconnecting", "{body}");
    assert_eq!(body["camera_id"], "status-main");
    assert!(!body.to_string().contains("duck"), "no login: {body}");
    let cameras = body["cameras"].as_array().unwrap();
    assert_eq!(cameras.len(), 2, "{body}");
    let (main, gate) = (&cameras[0], &cameras[1]);
    assert_eq!(main["id"], "status-main");
    assert_eq!(main["main"], true);
    assert_eq!(main["connected"], false);
    assert_eq!(main["state"], "disconnected");
    assert_eq!(main["source_kind"], "usb");
    assert_eq!(main["last_error"], "the camera is not plugged in");
    assert_eq!(gate["main"], false);
    assert_eq!(gate["connected"], true);
    assert_eq!(gate["state"], "running");
    assert_eq!(gate["source_kind"], "network");
    assert!(gate["last_frame_at"].is_string());

    // The list has both too, the lost one marked rather than missing.
    let body = get(&router, &token, "/api/v1/cameras").await;
    let listed: Vec<_> = body["cameras"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].clone(), c["connected"].clone(), c["state"].clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (json!("status-main"), json!(false), json!("disconnected")),
            (json!("status-gate"), json!(true), json!("running")),
        ]
    );
}

#[tokio::test]
async fn a_home_with_no_camera_lists_none_in_its_status() {
    let (router, token, _dir) = pond(true).await;
    let (status, _) = call(
        &router,
        Method::PUT,
        "/api/v1/settings",
        Some(&token),
        Some(json!({"vision_enabled": true, "vision_camera_id": "nobody-home"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    LiveCameraRegistry::global().update_camera("nobody-home", |s| s.state = VisionState::NoCamera);
    let body = get(&router, &token, "/api/v1/vision/status").await;
    assert_eq!(body["state"], "no_camera");
    assert_eq!(body["cameras"], json!([]));
}

/// The first bytes a stream of `camera` sends, if it sends any soon.
async fn first_of_stream(router: &axum::Router, token: &str, camera: &str) -> Option<usize> {
    let request = Request::builder()
        .uri(format!("/api/v1/camera/{camera}/stream"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut chunks = response.into_body().into_data_stream();
    tokio::time::timeout(std::time::Duration::from_millis(300), chunks.next())
        .await
        .ok()
        .flatten()
        .map(|chunk| chunk.unwrap().len())
}

#[tokio::test]
async fn an_old_picture_is_never_sent_as_the_live_one() {
    let (router, token, _dir) = pond(true).await;
    let registry = LiveCameraRegistry::global();
    let old = chrono::Utc::now() - chrono::Duration::hours(16);
    registry.update_frame_at("stale-desk", Arc::new(vec![1]), old);
    assert_eq!(first_of_stream(&router, &token, "stale-desk").await, None);
    let uri = "/api/v1/camera/stale-desk/snapshot";
    let (status, body) = call(&router, Method::GET, uri, Some(&token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    registry.update_frame("stale-desk", Arc::new(vec![1]));
    assert!(first_of_stream(&router, &token, "stale-desk")
        .await
        .is_some());
}

#[tokio::test]
async fn a_plugged_in_camera_taken_off_the_list_is_remembered_whichever_door_it_leaves_by() {
    for (door, name) in [
        ("/api/v1/settings", "one"),
        ("/api/v1/vision/config", "two"),
    ] {
        let (router, token, _dir) = pond(true).await;
        let address = format!("/dev/v4l/by-id/usb-removed-{name}-video-index0");
        let listed = json!([{"id": format!("removed-{name}"), "url": address}]);
        let save = |cameras: Value| {
            let (router, token) = (&router, &token);
            async move {
                let body = Some(json!({"vision_extra_cameras": cameras}));
                let (status, body) = call(router, Method::PUT, door, Some(token), body).await;
                assert_eq!(status, StatusCode::OK, "{door}: {body}");
                get(router, token, "/api/v1/settings").await["vision_removed_cameras"].clone()
            }
        };
        assert_eq!(save(listed.clone()).await, json!([]), "{door}");
        assert_eq!(save(json!([])).await, json!([address]), "{door}");
        assert_eq!(save(listed.clone()).await, json!([]), "{door}: added back");

        // The pond added it a moment ago, so a page opened before then only lacks it.
        LiveCameraRegistry::global().note_added(&address);
        assert_eq!(save(json!([])).await, json!([]), "{door}: a stale page");

        // A page that showed it names what it removes.
        assert_eq!(save(listed).await, json!([]), "{door}: listed");
        let body = json!({"vision_extra_cameras": [], "vision_removed_cameras": [address]});
        let (status, body) = call(&router, Method::PUT, door, Some(&token), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{door}: {body}");
        let stored = get(&router, &token, "/api/v1/settings").await;
        assert_eq!(stored["vision_removed_cameras"], json!([address]), "{door}");
    }
}

#[tokio::test]
async fn a_save_of_the_cameras_waits_for_the_pond_to_finish_changing_them() {
    let (router, token, _dir) = pond(true).await;
    for door in ["/api/v1/settings", "/api/v1/vision/config"] {
        let changing = LiveCameraRegistry::global().lock_camera_list().await;
        let body = Some(json!({"vision_extra_cameras": []}));
        let saving = call(&router, Method::PUT, door, Some(&token), body);
        tokio::pin!(saving);
        let early = tokio::time::timeout(std::time::Duration::from_millis(200), &mut saving).await;
        assert!(early.is_err(), "{door}");
        drop(changing);
        let (status, body) = saving.await;
        assert_eq!(status, StatusCode::OK, "{door}: {body}");
    }

    let _changing = LiveCameraRegistry::global().lock_camera_list().await;
    let body = Some(json!({"show_thinking": true}));
    let uri = "/api/v1/settings";
    let (status, body) = call(&router, Method::PUT, uri, Some(&token), body).await;
    assert_eq!(status, StatusCode::OK, "no camera in it: {body}");
}
