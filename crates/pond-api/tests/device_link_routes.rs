//! Linking a dashboard to a member works as pairing a phone does: the member and the household's
//! main member are both told and either may answer, or the pairing lock's recovery PIN is typed at
//! the dashboard. Phones and dashboards here pair for real, over the real pairing adapter.
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use pond_api::test_support::{app_state, pair_phone, TestState, TEST_SPKI_PIN};
use pond_api::{build_router, AppState};
use pond_core::mcp::mocks::mock_member_notifier::MockMemberNotifier;
use pond_core::security::ports::handshake::{Handshake, InitRequest, VerifyRequest};
use pond_core::user_data::domain::profile::{CreateProfileRequest, Role};
use pond_core::user_data::ports::device_attribution::DeviceAttribution;
use pond_infra::sqlite_device_attribution::SqliteDeviceAttribution;
use pond_infra::sqlite_handshake::SqliteHandshakeAdapter;
use serde_json::{json, Value};
use tower::ServiceExt;

const PIN: &str = "246810";
const WRONG: &str = "135790";

/// Jerry, the main member; Arlene, a member; Ada, a guest. Jerry and Arlene each have a phone.
struct Home {
    /// Peers on the pond's own loopback, which the LAN rule admits.
    router: axum::Router,
    /// The same pond, asked from the public internet.
    away: axum::Router,
    state: Arc<AppState>,
    handshake: Arc<SqliteHandshakeAdapter>,
    notices: Arc<MockMemberNotifier>,
    jerry: String,
    arlene: String,
    ada: String,
    jerry_phone: String,
    arlene_phone: String,
    _dir: tempfile::TempDir,
}

/// `peer` is the last octet of this home's own loopback address: the pairing limiter counts per
/// address for the whole test process.
async fn home(peer: u8) -> Home {
    home_where_arlene_hears_on(peer, "arlene-phone").await
}

/// As [`home`], with Arlene's notices queued for the device `hears_on`.
async fn home_where_arlene_hears_on(peer: u8, hears_on: &str) -> Home {
    let TestState {
        mut state,
        handshake,
        dir,
    } = app_state().await;
    let mut ids = Vec::new();
    for name in ["Jerry", "Arlene", "Ada"] {
        let member = CreateProfileRequest {
            display_name: name.into(),
            avatar_emoji: "duck".into(),
        };
        ids.push(state.profile_repo.create(member).await.unwrap().id);
    }
    let [jerry, arlene, ada]: [String; 3] = ids.try_into().unwrap();
    state
        .profile_repo
        .set_role(&ada, Role::Guest, None)
        .await
        .unwrap();
    let notices = Arc::new(
        MockMemberNotifier::new()
            .with_devices(&jerry, &["jerry-phone"])
            .with_devices(&arlene, &[hears_on]),
    );
    state.member_notifier = Some(notices.clone());
    let state = Arc::new(state);
    let bare = build_router(state.clone(), std::path::PathBuf::from("pond-desktop/dist"));
    let from = |ip: [u8; 4]| {
        bare.clone()
            .layer(MockConnectInfo(SocketAddr::from((ip, 40_000))))
    };
    let router = from([127, 0, 0, peer]);
    // The first member's phone to pair takes the main member's seat.
    let jerry_phone = phone(&router, &handshake, "jerry-phone", &jerry).await;
    let arlene_phone = phone(&router, &handshake, "arlene-phone", &arlene).await;
    Home {
        away: from([203, 0, 113, 9]),
        router,
        state,
        handshake,
        notices,
        jerry,
        arlene,
        ada,
        jerry_phone,
        arlene_phone,
        _dir: dir,
    }
}

async fn phone(
    router: &axum::Router,
    handshake: &SqliteHandshakeAdapter,
    client: &str,
    member: &str,
) -> String {
    let code = handshake
        .issue_pairing_code_for(Some(member))
        .await
        .unwrap()
        .code;
    handshake.mark_pairing_code_approved(&code).await.unwrap();
    let (status, paired) = pair_phone(router, &code, client, TEST_SPKI_PIN).await;
    assert_eq!(status, StatusCode::OK, "{paired}");
    paired["session_token"].as_str().expect("paired").to_owned()
}

async fn send(
    router: &axum::Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1{path}"));
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, body)
}

impl Home {
    /// A dashboard paired as the desktop app pairs, belonging to `member` or to nobody.
    async fn dashboard(&self, client: &str, member: Option<&str>) -> String {
        use base64::Engine as _;
        use hmac::Mac as _;
        let code = self
            .handshake
            .issue_pairing_code_for(member)
            .await
            .unwrap()
            .code;
        let challenge = self
            .handshake
            .init_handshake(InitRequest {
                client_id: client.into(),
                client_type: "desktop".into(),
                client_version: "test".into(),
            })
            .await
            .unwrap();
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(code.as_bytes()).unwrap();
        mac.update(
            &base64::engine::general_purpose::STANDARD
                .decode(&challenge.challenge)
                .unwrap(),
        );
        mac.update(client.as_bytes());
        let mac: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        self.handshake
            .verify_handshake(VerifyRequest {
                challenge_id: challenge.challenge_id,
                mac,
                device_name: Some("Pond dashboard".into()),
            })
            .await
            .unwrap()
            .session_token
            .expect("the dashboard paired")
    }

    async fn ask(&self, dashboard: &str, member: &str) -> (StatusCode, Value) {
        let body = json!({ "profile_id": member });
        let path = "/devices/self/link";
        let (status, _, body) = send(
            &self.router,
            Method::POST,
            path,
            Some(dashboard),
            Some(body),
        )
        .await;
        (status, body)
    }

    async fn by_pin(
        &self,
        dashboard: &str,
        member: &str,
        pin: &str,
    ) -> (StatusCode, HeaderMap, Value) {
        by_pin_from(&self.router, dashboard, member, pin).await
    }

    async fn status(&self, dashboard: &str) -> Value {
        let path = "/devices/self/link";
        let (status, _, body) = send(&self.router, Method::GET, path, Some(dashboard), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn answer(&self, phone: &str, request: &Value, how: &str) -> (StatusCode, Value) {
        let path = format!("/device-links/{}/{how}", request.as_str().unwrap());
        let (status, _, body) = send(&self.router, Method::POST, &path, Some(phone), None).await;
        (status, body)
    }

    /// Make the dashboard `dash` this member's, or nobody's, behind the link routes' back.
    async fn belongs_to(&self, member: Option<&str>) {
        SqliteDeviceAttribution::new(self.state.db.system.clone())
            .set_device_profile("dash", member)
            .await
            .unwrap();
    }

    async fn set_pin(&self) {
        self.handshake.set_recovery_pin(Some(PIN)).await.unwrap();
    }
}

async fn by_pin_from(
    router: &axum::Router,
    dashboard: &str,
    member: &str,
    pin: &str,
) -> (StatusCode, HeaderMap, Value) {
    let body = json!({ "profile_id": member, "pin": pin });
    let path = "/devices/self/link/recover";
    send(router, Method::POST, path, Some(dashboard), Some(body)).await
}

#[tokio::test]
async fn a_request_tells_the_member_and_the_main_member_and_says_who_heard() {
    let home = home(11).await;
    let dash = home.dashboard("dash", None).await;
    let (status, asked) = home.ask(&dash, &home.arlene).await;
    assert_eq!(status, StatusCode::OK, "{asked}");
    assert_eq!(
        asked["told"],
        json!([
            {"profile_id": home.arlene, "name": "Arlene", "delivery": "reached"},
            {"profile_id": home.jerry, "name": "Jerry", "delivery": "reached"},
        ]),
    );
    let sent = home.notices.sent();
    let to: Vec<_> = sent.iter().map(|(who, _)| who.as_str()).collect();
    assert_eq!(to, [home.arlene.as_str(), home.jerry.as_str()]);
    assert_eq!(sent[0].1.title, "A dashboard asks to be yours");
    assert_eq!(sent[1].1.title, "A dashboard asks to be Arlene's");
    for (_, notice) in &sent {
        let data = notice.data.as_ref().unwrap();
        assert_eq!(data["request_id"], asked["request_id"]);
        assert_eq!(data["open"], "devices");
    }
    let waiting = home.status(&dash).await;
    assert_eq!(waiting["pending"]["name"], "Arlene", "{waiting}");
    assert_eq!(
        waiting["main_member"],
        json!({"id": home.jerry, "name": "Jerry"})
    );
    assert_eq!(waiting["has_recovery_pin"], false, "{waiting}");
}

#[tokio::test]
async fn the_main_member_asked_for_themselves_gets_one_notice() {
    let home = home(12).await;
    let dash = home.dashboard("dash", None).await;
    let (_, asked) = home.ask(&dash, &home.jerry).await;
    assert_eq!(asked["told"].as_array().unwrap().len(), 1, "{asked}");
    let sent = home.notices.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.title, "A dashboard asks to be yours");
}

#[tokio::test]
async fn a_member_with_only_an_old_dashboard_is_not_said_to_have_been_told_on_a_phone() {
    let home = home_where_arlene_hears_on(13, "old-dash").await;
    home.dashboard("old-dash", Some(&home.arlene)).await;
    let registry = &home.state.device_registry;
    registry.unregister("arlene-phone").await.unwrap();
    let dash = home.dashboard("dash", None).await;
    let (status, asked) = home.ask(&dash, &home.arlene).await;
    assert_eq!(status, StatusCode::OK, "{asked}");
    assert_eq!(asked["told"][0]["delivery"], "no_phone", "{asked}");
    assert_eq!(asked["told"][1]["delivery"], "reached", "{asked}");
}

#[tokio::test]
async fn a_phone_the_notice_did_not_get_to_is_not_said_to_be_missing() {
    // Arlene has a phone; only her old dashboard's copy of the notice was queued.
    let home = home_where_arlene_hears_on(20, "old-dash").await;
    home.dashboard("old-dash", Some(&home.arlene)).await;
    let dash = home.dashboard("dash", None).await;
    let (status, asked) = home.ask(&dash, &home.arlene).await;
    assert_eq!(status, StatusCode::OK, "{asked}");
    assert_eq!(asked["told"][0]["delivery"], "failed", "{asked}");
    let (status, body) = home
        .answer(&home.arlene_phone, &asked["request_id"], "approve")
        .await;
    assert_eq!(status, StatusCode::OK, "she can still accept on it: {body}");
}

#[tokio::test]
async fn either_of_the_two_may_answer() {
    let home = home(14).await;
    let dash = home.dashboard("dash", None).await;
    let (_, asked) = home.ask(&dash, &home.arlene).await;
    let (status, body) = home
        .answer(&home.arlene_phone, &asked["request_id"], "decline")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(home.status(&dash).await["linked_to"].is_null());

    let (_, asked) = home.ask(&dash, &home.arlene).await;
    let (status, body) = home
        .answer(&home.jerry_phone, &asked["request_id"], "approve")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(home.status(&dash).await["linked_to"]["id"], home.arlene);
}

#[tokio::test]
async fn the_recovery_pin_links_the_dashboard_as_an_approval_does() {
    let home = home(15).await;
    home.set_pin().await;
    // Paired and never seen since: what an approval retires.
    home.dashboard("old-dash", Some(&home.arlene)).await;
    sqlx::query("UPDATE devices SET last_seen = '2026-01-01T00:00:00Z' WHERE id = 'old-dash'")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    let dash = home.dashboard("dash", None).await;
    // Waiting on Jerry when the person decides it is Arlene's after all.
    let (_, waiting) = home.ask(&dash, &home.jerry).await;
    assert_eq!(home.status(&dash).await["has_recovery_pin"], true);

    let (status, _, linked) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["approved"], true, "{linked}");
    assert_eq!(linked["retired"], json!(["old-dash"]), "{linked}");
    let now = home.status(&dash).await;
    assert_eq!(now["linked_to"]["id"], home.arlene, "{now}");
    assert!(now["pending"].is_null(), "{now}");
    let (status, _) = home
        .answer(&home.jerry_phone, &waiting["request_id"], "approve")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the open request is closed");

    let sent = home.notices.sent();
    let [_, (first, hers), (second, his)] = sent.as_slice() else {
        panic!("the request's notice, then one each for the link: {sent:?}");
    };
    assert_eq!(first, &home.arlene, "her conversations can be read there");
    assert!(
        hers.body.contains("your conversations") && hers.body.contains("ask Jerry"),
        "{}",
        hers.body
    );
    assert_eq!(second, &home.jerry, "the PIN spoke for the main member");
    assert!(his.body.contains("Arlene's conversations"), "{}", his.body);
    for notice in [hers, his] {
        assert_eq!(notice.title, "A dashboard was linked with the recovery PIN");
    }
}

#[tokio::test]
async fn the_main_member_linked_by_pin_is_told_once() {
    let home = home(21).await;
    home.set_pin().await;
    let dash = home.dashboard("dash", None).await;
    let (status, _, linked) = home.by_pin(&dash, &home.jerry, PIN).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    let sent = home.notices.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, home.jerry);
    assert!(
        sent[0].1.body.contains("your conversations"),
        "{}",
        sent[0].1.body
    );
}

#[tokio::test]
async fn a_yes_for_a_dashboard_that_became_somebodys_changes_nothing() {
    let home = home(22).await;
    let dash = home.dashboard("dash", None).await;
    let (_, asked) = home.ask(&dash, &home.arlene).await;
    home.belongs_to(Some(&home.jerry)).await;
    let (status, body) = home
        .answer(&home.arlene_phone, &asked["request_id"], "approve")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "already_linked");
    assert_eq!(home.status(&dash).await["linked_to"]["id"], home.jerry);
}

/// The PIN takes a while to check, and a phone may say yes meanwhile: whichever links the
/// dashboard first, the other is refused and does not take it over.
#[tokio::test]
async fn a_pin_and_a_phones_yes_at_once_link_the_dashboard_once() {
    let home = home(23).await;
    home.set_pin().await;
    let dash = home.dashboard("dash", None).await;
    for _ in 0..4 {
        home.belongs_to(None).await;
        let (_, asked) = home.ask(&dash, &home.arlene).await;
        let ((pin, _, by_pin), (phone, by_phone)) = tokio::join!(
            home.by_pin(&dash, &home.jerry, PIN),
            home.answer(&home.arlene_phone, &asked["request_id"], "approve"),
        );
        let owner = match (pin, phone) {
            (StatusCode::OK, StatusCode::NOT_FOUND) => &home.jerry,
            (StatusCode::CONFLICT, StatusCode::OK) => &home.arlene,
            _ => panic!("one of them links it: {pin} {by_pin}, {phone} {by_phone}"),
        };
        assert_eq!(&home.status(&dash).await["linked_to"]["id"], owner);
    }
}

/// Read again and again while a phone says yes, the dashboard is waiting or linked, never neither:
/// neither is what a declined request looks like.
#[tokio::test]
async fn an_approved_request_never_reads_as_declined() {
    let home = home(24).await;
    let dash = home.dashboard("dash", None).await;
    for _ in 0..12 {
        home.belongs_to(None).await;
        let (_, asked) = home.ask(&dash, &home.arlene).await;
        let watch = async {
            for _ in 0..200 {
                let now = home.status(&dash).await;
                if !now["linked_to"].is_null() {
                    assert!(now["pending"].is_null(), "linked, so not waiting: {now}");
                    return;
                }
                assert!(!now["pending"].is_null(), "neither: {now}");
            }
            panic!("the approval never showed");
        };
        let ((status, body), ()) = tokio::join!(
            home.answer(&home.arlene_phone, &asked["request_id"], "approve"),
            watch,
        );
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn a_wrong_pin_counts_against_the_same_limit_as_pairing() {
    let home = home(16).await;
    home.set_pin().await;
    let dash = home.dashboard("dash", None).await;
    // A phone the lock holds, whose own recovery spends the same tries.
    let code = home.handshake.issue_pairing_code().await.unwrap().code;
    let (_, held) = pair_phone(&home.router, &code, "stranger", TEST_SPKI_PIN).await;
    let held = &held["pairing_request"];
    let pairing = |pin: &str| {
        let body = json!({
            "request_id": held["request_id"], "claim_secret": held["claim_secret"], "pin": pin,
        });
        let router = home.router.clone();
        async move {
            let path = "/handshake/pairing-request/recover";
            send(&router, Method::POST, path, None, Some(body)).await
        }
    };
    let (status, _, body) = pairing(WRONG).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["tries_left"], 4, "{body}");
    for left in [3, 2, 1] {
        let (status, _, body) = home.by_pin(&dash, &home.arlene, WRONG).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body, json!({"error": "wrong_pin", "tries_left": left}));
    }
    let (status, headers, body) = home.by_pin(&dash, &home.arlene, WRONG).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"], "pin_cooling", "{body}");
    let wait = body["retry_after_secs"].as_i64().unwrap();
    assert!((1..=30).contains(&wait), "{body}");
    assert_eq!(headers[header::RETRY_AFTER], wait.to_string().as_str());

    // Cooling holds both, even for the right PIN.
    let (status, _, body) = pairing(PIN).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let (status, _, body) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(home.status(&dash).await["linked_to"].is_null());
}

#[tokio::test]
async fn the_pin_links_only_what_an_approval_could_and_a_refusal_spends_no_try() {
    let home = home(17).await;
    home.set_pin().await;
    let dash = home.dashboard("dash", None).await;
    let owned = home.dashboard("arlenes-dash", Some(&home.arlene)).await;
    for (what, token, member, status, error) in [
        (
            "a guest",
            &dash,
            &home.ada,
            StatusCode::BAD_REQUEST,
            "not_a_member",
        ),
        (
            "a linked dashboard",
            &owned,
            &home.jerry,
            StatusCode::CONFLICT,
            "already_linked",
        ),
        (
            "a phone",
            &home.arlene_phone,
            &home.jerry,
            StatusCode::CONFLICT,
            "not_a_dashboard",
        ),
    ] {
        let (got, _, body) = home.by_pin(token, member, PIN).await;
        assert_eq!(got, status, "{what}: {body}");
        assert_eq!(body["error"], error, "{what}");
        let (got, _, body) = home.by_pin(token, member, WRONG).await;
        assert_eq!(got, status, "{what}, with a wrong PIN: {body}");
    }
    let (status, _, body) = by_pin_from(&home.away, &dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "pairing_requires_lan");

    let (_, _, body) = home.by_pin(&dash, &home.arlene, WRONG).await;
    assert_eq!(
        body["tries_left"], 4,
        "nothing before this cost a try: {body}"
    );
}

#[tokio::test]
async fn with_no_pin_or_nobody_for_it_to_speak_for_the_dashboard_is_told_so() {
    let home = home(18).await;
    let dash = home.dashboard("dash", None).await;
    let (status, _, body) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "no_recovery_pin");

    // The lock being off changes nothing here: whose conversations a dashboard reads is still
    // the household's to say, and the PIN still says it.
    home.set_pin().await;
    home.handshake.set_pairing_locked(false).await.unwrap();
    sqlx::query("UPDATE pairing_lock SET owner_profile_id = NULL")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    let (status, _, body) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "no_main_member");
    home.handshake
        .set_pairing_owner(&home.jerry, true)
        .await
        .unwrap();
    let (status, _, body) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let owner = SqliteDeviceAttribution::new(home.state.db.system.clone())
        .device_profile("dash")
        .await
        .unwrap();
    assert_eq!(owner.as_deref(), Some(home.arlene.as_str()));
}

/// Everything logged on this thread, fields included.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_pin_is_neither_logged_nor_echoed() {
    let home = home(19).await;
    home.set_pin().await;
    let dash = home.dashboard("dash", None).await;
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (_, _, refused) = home.by_pin(&dash, &home.arlene, WRONG).await;
    let (status, _, linked) = home.by_pin(&dash, &home.arlene, PIN).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    let logged = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    for pin in [PIN, WRONG] {
        assert!(!format!("{refused}{linked}").contains(pin));
        assert!(!logged.contains(pin), "a PIN reached a log line");
    }
}
