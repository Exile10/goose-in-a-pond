//! Every route the router serves is in exactly one audience list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{ended_when_not, enforced, route_name, still_signed_in, HOUSEHOLD, MEMBERS, OWNER};
use axum::body::Body;
use axum::http::Method;
use axum::response::Response;
use futures::StreamExt;
use std::time::Duration;

/// The handler asks who is calling: it answers from that member's own rows, or checks a role, the
/// host credential or an internal token itself.
const CALLER_CHECKED: &[&str] = &[
    "GET /admin/caches",
    "POST /admin/caches/{id}/clear",
    "POST /admin/enroll",
    "POST /admin/factory-reset",
    "DELETE /admin/files",
    "GET /admin/files",
    "GET /admin/health",
    "DELETE /admin/key",
    "POST /admin/lock",
    "GET /admin/overview",
    "GET /admin/power",
    "PUT /admin/power/mode",
    "POST /admin/power/restart",
    "GET /admin/reliability",
    "GET /admin/status",
    "GET /admin/tasks",
    "DELETE /admin/tasks/{id}",
    "DELETE /admin/tasks/{id}/artifacts/{artifact_id}",
    "POST /admin/unlock",
    "POST /agent/chat/stream",
    "GET /agent/extras",
    "GET /agents/prefills",
    "GET /agents/suggestions",
    "POST /agents/suggestions/{template}/dismiss",
    "GET /agents/voice",
    "POST /chat",
    "POST /chat/runs/{run_id}/cancel",
    "GET /chat/runs/{run_id}/events",
    "DELETE /chat/sends/{client_message_id}",
    "GET /chat/sends/{client_message_id}",
    "POST /chat/stream",
    "GET /connections",
    "POST /connections/bluetooth/connect",
    "DELETE /connections/bluetooth/devices/{address}",
    "POST /connections/bluetooth/disconnect",
    "POST /connections/bluetooth/power",
    "POST /connections/bluetooth/scan",
    "POST /connections/wifi/join",
    "DELETE /connections/wifi/networks/{ssid}",
    "GET /context/items",
    "GET /context/sources",
    "POST /context/sources",
    "DELETE /context/sources/{id}",
    "GET /device-links",
    "POST /device-links/{id}/approve",
    "POST /device-links/{id}/decline",
    "GET /devices/self",
    "GET /devices/self/link",
    "POST /devices/self/link",
    "POST /devices/self/link/recover",
    "DELETE /devices/{id}",
    "PUT /devices/{id}",
    "DELETE /devices/{id}/push-token",
    "POST /devices/{id}/push-token",
    "POST /extension/egress",
    "DELETE /faces/profile/{profile_id}",
    "GET /faces/profile/{profile_id}",
    "DELETE /faces/profile/{profile_id}/threshold",
    "GET /faces/profile/{profile_id}/threshold",
    "PUT /faces/profile/{profile_id}/threshold",
    "POST /faces/register",
    "POST /faces/register-from-camera",
    "POST /handshake",
    "POST /handshake/init",
    "GET /handshake/pairing-code",
    "POST /handshake/pairing-code",
    "POST /handshake/pairing-request/claim",
    "POST /handshake/pairing-request/recover",
    "POST /handshake/pake/init",
    "POST /handshake/pake/verify",
    "POST /handshake/revoke",
    "POST /handshake/spoken-code",
    "POST /handshake/verify",
    "GET /health",
    "PUT /location/device",
    "GET /long-tasks",
    "GET /long-tasks/deep-research",
    "GET /long-tasks/queue",
    "GET /long-tasks/{id}",
    "GET /long-tasks/{id}/artifacts/{artifact_id}",
    "POST /long-tasks/{id}/cancel",
    "GET /long-tasks/{id}/export",
    "POST /long-tasks/{id}/extend",
    "GET /long-tasks/{id}/report",
    "POST /mcp/tools/call",
    "GET /me/about",
    "POST /me/about",
    "GET /me/about/archived",
    "DELETE /me/about/{id}",
    "PATCH /me/about/{id}",
    "POST /me/about/{id}/restore",
    "GET /me/agents",
    "PUT /me/agents/{id}",
    "GET /me/anchors",
    "POST /me/anchors",
    "GET /me/anchors/{id}",
    "PATCH /me/anchors/{id}",
    "POST /me/anchors/{id}/confirm",
    "POST /me/anchors/{id}/dismiss",
    "PUT /me/anchors/{id}/shares",
    "POST /me/anchors/{id}/stop",
    "DELETE /me/captures",
    "GET /me/captures",
    "POST /me/captures",
    "PUT /me/captures/settings",
    "DELETE /me/captures/{id}",
    "GET /me/captures/{id}/picture",
    "GET /me/cards/{kind}/{id}",
    "GET /me/cart",
    "POST /me/cart",
    "DELETE /me/cart/{id}",
    "GET /me/cart/{id}",
    "PATCH /me/cart/{id}",
    "POST /me/cart/{id}/check",
    "GET /me/catalog",
    "DELETE /me/check-ins",
    "GET /me/check-ins",
    "POST /me/check-ins",
    "PUT /me/check-ins/plan",
    "DELETE /me/check-ins/{id}",
    "GET /me/connectors",
    "POST /me/connectors/webhook",
    "POST /me/connectors/{id}/connect",
    "POST /me/connectors/{id}/disconnect",
    "GET /me/deliverables/{id}",
    "GET /me/deliverables/{id}/file",
    "POST /me/deliverables/{id}/refresh",
    "POST /me/deliverables/{id}/reject",
    "POST /me/deliverables/{id}/seen",
    "GET /me/dont",
    "POST /me/dont",
    "DELETE /me/dont/{id}",
    "GET /me/engine/jobs",
    "GET /me/facts",
    "POST /me/facts",
    "POST /me/facts/rebuild",
    "DELETE /me/facts/{id}",
    "PATCH /me/facts/{id}",
    "DELETE /me/feedback",
    "GET /me/feedback",
    "GET /me/goose/activity",
    "POST /me/goose/activity/seen",
    "POST /me/goose/activity/{id}/undo",
    "GET /me/hooks/sources",
    "GET /me/idea-cards",
    "POST /me/idea-cards",
    "POST /me/idea-cards/refresh",
    "POST /me/idea-cards/{id}/deeper",
    "POST /me/idea-cards/{id}/dismiss",
    "POST /me/idea-cards/{id}/do",
    "POST /me/idea-cards/{id}/save",
    "POST /me/idea-cards/{id}/unsave",
    "GET /me/ideas",
    "POST /me/ideas/refresh",
    "GET /me/ideas/{id}",
    "POST /me/ideas/{id}/dismiss",
    "POST /me/ideas/{id}/goose",
    "POST /me/ideas/{id}/mine",
    "GET /me/intentions",
    "DELETE /me/intentions/{id}",
    "GET /me/interests",
    "POST /me/interests",
    "GET /me/interests/interview",
    "POST /me/interests/interview",
    "POST /me/interests/interview/answer",
    "POST /me/interests/interview/approve",
    "POST /me/interests/interview/finish",
    "DELETE /me/interests/{id}",
    "PATCH /me/interests/{id}",
    "GET /me/interview",
    "POST /me/interview",
    "POST /me/interview/answer",
    "POST /me/interview/approve",
    "POST /me/interview/finish",
    "GET /me/ledger",
    "DELETE /me/ledger/{id}",
    "PATCH /me/ledger/{id}",
    "GET /me/news",
    "GET /me/news/digests",
    "GET /me/news/digests/{id}",
    "GET /me/news/digests/{id}/listen",
    "POST /me/news/digests/{id}/speak",
    "GET /me/news/history",
    "POST /me/news/refresh",
    "GET /me/news/settings",
    "PUT /me/news/settings",
    "GET /me/news/stories/{id}",
    "POST /me/news/stories/{id}/feedback",
    "POST /me/news/stories/{id}/read",
    "GET /me/notes",
    "DELETE /me/notes/{id}",
    "POST /me/places",
    "DELETE /me/places/{id}",
    "POST /me/places/{id}/event",
    "GET /me/portrait",
    "GET /me/questions",
    "POST /me/questions/batches/{id}/answer",
    "POST /me/questions/batches/{id}/enough",
    "POST /me/questions/{id}/answer",
    "POST /me/questions/{id}/skip",
    "DELETE /me/screenshots",
    "GET /me/screenshots",
    "POST /me/screenshots",
    "PUT /me/screenshots",
    "DELETE /me/screenshots/{id}",
    "GET /me/todos",
    "POST /me/todos",
    "GET /me/todos/offers",
    "POST /me/todos/offers/{reminder_id}/accept",
    "POST /me/todos/offers/{reminder_id}/decline",
    "DELETE /me/todos/{id}",
    "PATCH /me/todos/{id}",
    "POST /me/todos/{id}/answer",
    "GET /memories",
    "POST /memories",
    "DELETE /memories/{id}",
    "PUT /memories/{id}",
    "POST /models/{category}/{name}/activate",
    "GET /notifications/history",
    "POST /notifications/history/read",
    "GET /notifications/pending",
    "GET /notifications/stream",
    "POST /notifications/{id}/ack",
    "POST /notifications/{id}/opened",
    "POST /oauth/refresh",
    "POST /onboard/complete",
    "POST /onboard/reset",
    "GET /pairing/lock",
    "PUT /pairing/lock",
    "PUT /pairing/owner",
    "DELETE /pairing/recovery-pin",
    "PUT /pairing/recovery-pin",
    "POST /pairing/recovery-pin/recover",
    "GET /pairing/requests",
    "POST /pairing/requests/{id}/approve",
    "POST /pairing/requests/{id}/decline",
    "POST /player/command",
    "GET /player/status",
    "DELETE /presence/phone",
    "GET /presence/phone",
    "POST /presence/phone",
    "GET /profiles",
    "POST /profiles",
    "DELETE /profiles/{id}",
    "GET /profiles/{id}",
    "PATCH /profiles/{id}",
    "GET /profiles/{id}/devices",
    "DELETE /profiles/{id}/devices/{device_id}",
    "PUT /profiles/{id}/devices/{device_id}",
    "GET /profiles/{id}/interview",
    "POST /profiles/{id}/interview",
    "POST /profiles/{id}/interview/approve",
    "GET /profiles/{id}/notes",
    "DELETE /profiles/{id}/notes/{key}",
    "PUT /profiles/{id}/notes/{key}",
    "DELETE /profiles/{id}/picture",
    "PUT /profiles/{id}/picture",
    "PUT /profiles/{id}/role",
    "GET /prompts",
    "GET /prompts/{name}",
    "GET /proposals",
    "POST /proposals/{id}/decide",
    "GET /recipes",
    "POST /recipes/validate",
    "POST /recipes/{name}/run",
    "GET /reminders",
    "POST /reminders/{id}/dismiss",
    "POST /rides/quote",
    "GET /rides/{id}",
    "POST /rides/{id}/cancel",
    "POST /rides/{id}/confirm",
    "POST /rides/{id}/decline",
    "GET /rooms",
    "PUT /rooms/{id}/guest-access",
    "GET /rules",
    "DELETE /rules/{id}",
    "GET /rules/{id}",
    "PUT /rules/{id}",
    "POST /rules/{id}/pause",
    "POST /rules/{id}/resume",
    "GET /saved-items",
    "POST /saved-items",
    "GET /saved-items/collections",
    "DELETE /saved-items/{id}",
    "GET /saved-items/{id}",
    "PATCH /saved-items/{id}",
    "POST /saved-items/{id}/watch",
    "GET /schedules",
    "GET /schedules/upcoming",
    "DELETE /schedules/{id}",
    "PUT /schedules/{id}",
    "POST /schedules/{id}/missed/run",
    "POST /schedules/{id}/missed/skip",
    "POST /schedules/{id}/pause",
    "POST /schedules/{id}/resume",
    "POST /schedules/{id}/run-now",
    "GET /schedules/{id}/runs",
    "GET /sessions",
    "DELETE /sessions/{session_id}",
    "PATCH /sessions/{session_id}",
    "DELETE /sessions/{session_id}/active-run",
    "GET /sessions/{session_id}/active-run",
    "GET /sessions/{session_id}/attachments/{attachment_id}",
    "POST /sessions/{session_id}/compact",
    "POST /sessions/{session_id}/identify-user",
    "GET /sessions/{session_id}/messages",
    "DELETE /sessions/{session_id}/messages/{message_id}",
    "PUT /sessions/{session_id}/messages/{message_id}/feedback",
    "POST /sessions/{session_id}/messages/{message_id}/offer",
    "POST /sessions/{session_id}/retitle",
    "DELETE /sessions/{session_id}/user",
    "GET /sessions/{session_id}/user",
    "PUT /sessions/{session_id}/user",
    "GET /settings",
    "PUT /settings",
    "GET /setup/status",
    "GET /skills",
    "GET /suggestions",
    "GET /system/info",
    "GET /telemetry/summary",
    "GET /telemetry/turns",
    "POST /test/speak",
    "POST /tools/invoke",
    "POST /tts",
    "GET /uber/accounts",
    "POST /uber/accounts/connect",
    "DELETE /uber/accounts/{profile_id}",
    "DELETE /users/{profile_id}/biometrics",
    "DELETE /voice/calibrate",
    "POST /voice/calibrate",
    "GET /voice/prints",
    "DELETE /voice/prints/{profile_id}",
    "GET /voice/room",
    "GET /voice/room/events",
    "POST /voice/takes",
    "POST /voice/tts/apply",
    "GET /web-forms/{id}",
    "POST /web-forms/{id}/confirm",
    "POST /web-forms/{id}/decline",
    "GET /web-watches",
    "POST /web-watches",
    "GET /web-watches/spoken-alerts",
    "PUT /web-watches/spoken-alerts",
    "DELETE /web-watches/{id}",
    "GET /web-watches/{id}",
    "PATCH /web-watches/{id}",
];

/// Anyone paired, guests included, and whoever `PUBLIC_ROUTES` lets in without a token. Nothing here
/// may name one member, or hold what only they should see.
const PAIRED: &[&str] = &[
    "GET /admin/factory-reset/status",
    "GET /agent/tools",
    "GET /browser",
    "POST /camera/events",
    "GET /connections/wifi/networks",
    "GET /context/index/health",
    "GET /dev/goose",
    "GET /developer/debug",
    "GET /devices",
    "GET /devices/discovered",
    "GET /devices/events",
    "POST /devices/{id}/heartbeat",
    "POST /devices/{id}/offline",
    "GET /extensions",
    "POST /faces/enroll-quality",
    "POST /faces/identify",
    "POST /faces/identify-burst",
    "GET /faces/models",
    "POST /handshake/refresh",
    "POST /hooks/in/{token}",
    "GET /lane",
    "POST /location/detect",
    "GET /marketplace",
    "GET /matter/status",
    "GET /mcp/resources",
    "GET /me/hub",
    "GET /memories/extraction-status",
    "GET /mesh/peers",
    "GET /mesh/peers/{peer_id}/capabilities",
    "GET /mesh/self",
    "GET /mesh/settlement",
    "GET /models",
    "GET /models/active-roles",
    "GET /models/capabilities",
    "GET /models/disk-usage",
    "GET /models/download/progress",
    "GET /models/memory-status",
    "GET /models/ollama",
    "GET /models/search/gguf",
    "GET /models/search/gguf/files",
    "GET /models/search/llamafile",
    "GET /models/vision-status",
    "POST /music/control",
    "GET /music/now-playing",
    "GET /musickit/developer-token",
    "GET /network/status",
    "GET /oauth/callback",
    "GET /oauth/providers",
    "GET /oauth/status/{state}",
    "POST /onboard",
    "GET /onboard/status",
    "POST /onboard/step/{name}",
    "POST /player/egress-policy",
    "GET /player/events",
    "POST /player/reply",
    "GET /player/state",
    "POST /player/state",
    "GET /profiles/{id}/picture",
    "POST /report-images/for-pages",
    "GET /report-images/{key}",
    "GET /rooms/{id}",
    "GET /rooms/{id}/devices",
    "POST /sensors",
    "POST /suggestions/{id}/taken",
    "GET /test",
    "GET /time/zones",
    "POST /transcribe",
    "GET /usage/summary",
    "GET /voice/prints/model/file",
    "POST /voice/room/interrupt",
    "POST /voice/room/pause",
    "POST /voice/room/resume",
    "POST /voice/sample",
    "POST /voice/tts/prewarm",
    "GET /voice/tts/status",
    "POST /voice/tts/unload",
    "POST /voice/wake/check",
    "GET /warmup",
    "GET /weather",
    "GET /web-search",
];

struct Route {
    name: String,
    handler: String,
    file: String,
}

fn sources() -> BTreeMap<String, String> {
    fn walk(dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
                let name = path.file_stem().unwrap().to_string_lossy();
                out.insert(name.into_owned(), code.to_owned());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out
}

/// What the parenthesis opened just before `text` holds.
fn balanced(text: &str) -> &str {
    let mut depth = 1;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &text[..i];
        }
    }
    panic!("unbalanced: {}", &text[..text.len().min(80)]);
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn routes(sources: &BTreeMap<String, String>) -> Vec<Route> {
    let mut out = Vec::new();
    for (file, text) in sources {
        // These build routers of their own: test fixtures, dev pages and listener wrappers.
        if ["lib", "host_guard", "insecure_dev", "mod"].contains(&file.as_str()) {
            continue;
        }
        for (at, open) in text.match_indices(".route(") {
            let call = balanced(&text[at + open.len()..]);
            let mut quoted = call.splitn(3, '"');
            let (_, Some(path), Some(methods)) = (quoted.next(), quoted.next(), quoted.next())
            else {
                continue;
            };
            for method in ["get", "post", "put", "patch", "delete"] {
                let needle = format!("{method}(");
                for (i, _) in methods.match_indices(&needle) {
                    if methods[..i].chars().next_back().is_some_and(is_word) {
                        continue;
                    }
                    let handler: String = methods[i + needle.len()..]
                        .trim_start()
                        .chars()
                        .take_while(|c| is_word(*c) || *c == ':')
                        .collect();
                    let mut parts = handler.rsplit("::");
                    let name = parts.next().unwrap().to_owned();
                    let module = parts.next().filter(|m| *m != "crate");
                    out.push(Route {
                        name: format!("{} {path}", method.to_uppercase()),
                        handler: name,
                        file: module.unwrap_or(file).to_owned(),
                    });
                }
            }
        }
    }
    out
}

#[test]
fn every_route_names_its_audience() {
    let served: BTreeSet<String> = routes(&sources()).into_iter().map(|r| r.name).collect();
    assert!(
        served.len() > 400,
        "parsed only {} routes: the parser broke",
        served.len()
    );
    let mut listed = BTreeSet::new();
    for route in [OWNER, HOUSEHOLD, MEMBERS, CALLER_CHECKED, PAIRED].concat() {
        assert!(listed.insert(route.to_owned()), "{route} is listed twice");
    }
    let unlisted: Vec<_> = served.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&served).collect();
    assert!(
        unlisted.is_empty() && gone.is_empty(),
        "decide who each route is for, and list it.\nin no audience: {unlisted:?}\nno longer served: {gone:?}"
    );
}

/// A handler that never looks at the caller cannot be checking them.
#[test]
fn a_handler_said_to_check_the_caller_takes_the_caller() {
    let sources = sources();
    let mut blind = Vec::new();
    for route in routes(&sources) {
        if !CALLER_CHECKED.contains(&route.name.as_str()) {
            continue;
        }
        let text = &sources[&route.file];
        let signature = ["(", "<"].iter().find_map(|open| {
            let at = text.find(&format!("async fn {}{open}", route.handler))?;
            let args = at + text[at..].find('(')? + 1;
            Some(balanced(&text[args..]))
        });
        let signature = signature.unwrap_or_else(|| panic!("no handler for {}", route.name));
        let looks = ["Principal", "Caller", "ConnectInfo", "HeaderMap"];
        if !looks.iter().any(|kind| signature.contains(kind)) {
            blind.push(route.name);
        }
    }
    assert!(
        blind.is_empty(),
        "these never look at the caller: {blind:?}"
    );
}

#[test]
fn a_head_request_is_the_get_it_answers_from() {
    let name = route_name(&Method::HEAD, "/api/v1/logs");
    assert_eq!(name, "GET /logs");
    assert!(enforced(&name).is_some());
    assert!(enforced(&route_name(&Method::GET, "/api/v1/health")).is_none());
}

/// A stream that says one thing and then stays open.
fn open_stream() -> Response {
    let said = futures::stream::iter([Ok::<_, std::io::Error>("hello")]);
    Response::new(Body::from_stream(said.chain(futures::stream::pending())))
}

#[tokio::test]
async fn a_stream_ends_once_its_check_says_no_and_not_before() {
    let mut asked = 0;
    let answer = ended_when_not(open_stream(), Duration::from_millis(5), move || {
        asked += 1;
        std::future::ready(asked < 4)
    });
    let read = axum::body::to_bytes(answer.into_body(), 1024);
    let read = tokio::time::timeout(Duration::from_secs(10), read).await;
    let read = read.expect("the stream was left open").unwrap();
    assert_eq!(&read[..], b"hello", "what came first is still delivered");

    let answer = ended_when_not(open_stream(), Duration::from_millis(5), || {
        std::future::ready(true)
    });
    let read = axum::body::to_bytes(answer.into_body(), 1024);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), read)
            .await
            .is_err(),
        "a stream whose check says yes stays open"
    );
}

#[tokio::test]
async fn a_whole_answer_is_never_checked() {
    let answer = ended_when_not(
        Response::new(Body::from("done")),
        Duration::ZERO,
        || -> std::future::Ready<bool> { panic!("a whole answer was checked") },
    );
    let read = axum::body::to_bytes(answer.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&read[..], b"done");
}

#[tokio::test]
async fn a_check_that_fails_keeps_the_stream() {
    let pond = crate::test_support::app_state().await;
    assert!(
        !still_signed_in(&pond.state, "never-paired").await,
        "a device with no session is signed out"
    );
    pond.state.db.system.close().await;
    assert!(still_signed_in(&pond.state, "never-paired").await);
}
