//! A conversation that is nobody's is the household's to read, and the device's it began on. A
//! guest, or a tablet linked to nobody, finds the others missing on every route that reads,
//! continues or changes one, and naming a member's conversation never makes a caller that member.

#[path = "support/household.rs"]
mod support;

use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use futures::StreamExt;
use pond_core::models::domain::message::ChatMessage;
use pond_core::models::domain::room_voice::LastHeard;
use pond_core::models::mocks::mock_room_voice::MockRoomVoice;
use pond_core::models::ports::agent::Agent;
use pond_core::shared::domain::agent::{WorkflowEvent, WorkflowState};
use pond_core::shared::mocks::mock_agent::MockAgent;
use pond_core::user_data::domain::recipe::AgentRecipe;
use pond_core::user_data::domain::session::{
    IdentificationSource, SessionIdentity, SessionMessage, SessionSurface,
};
use pond_core::user_data::ports::recipe::AgentRecipeRepository;
use pond_infra::sqlite_recipe::SqliteRecipeRepository;
use serde_json::{json, Value};
use support::{household_with, Household, ADA, JERRY, LIZ, TABLET};
use tower::ServiceExt;

struct Pond {
    home: Household,
    agent: Arc<MockAgent>,
}

/// The household with an agent that records what it was asked, and one recipe to run.
async fn pond() -> Pond {
    let agent = Arc::new(MockAgent::new());
    let engine: Arc<dyn Agent> = agent.clone();
    let home = household_with(|state| {
        state.agent = engine;
        state.recipe_repo = Some(Arc::new(SqliteRecipeRepository::new(
            state.db.system.clone(),
        )));
    })
    .await;
    Pond { home, agent }
}

async fn device_of(home: &Household, name: &str) -> String {
    let devices = home.state.device_registry.list_devices().await.unwrap();
    devices.into_iter().find(|d| d.name == name).unwrap().id
}

/// A conversation with one message, begun on `device`.
async fn conversation(home: &Household, id: &str, device: Option<&str>) {
    let storage = &home.state.session_storage;
    storage.create_session(id.into()).await.unwrap();
    if let Some(name) = device {
        let device = device_of(home, name).await;
        storage
            .mark_surface(id, SessionSurface::Phone, Some(&device))
            .await
            .unwrap();
    }
    storage
        .add_message(
            id.into(),
            SessionMessage::new(
                format!("{id}-m1"),
                id.into(),
                ChatMessage::user("the bins go out on Friday"),
            ),
        )
        .await
        .unwrap();
}

async fn identify(home: &Household, id: &str, member: &str, source: IdentificationSource) {
    home.state
        .session_storage
        .set_session_identity(
            id,
            &SessionIdentity {
                profile_id: Some(member.into()),
                source,
                confidence: None,
            },
        )
        .await
        .unwrap();
}

/// Nobody's three: begun on no device that was kept, on the tablet, and on Ada's phone.
async fn nobodys(home: &Household) {
    conversation(home, "old-chat", None).await;
    conversation(home, "tablet-chat", Some("Kitchen tablet")).await;
    conversation(home, "ada-chat", Some("Ada's phone")).await;
}

/// The conversations of nobody's each caller may read.
const READS: [(&str, &[&str]); 4] = [
    (JERRY, &["old-chat", "tablet-chat", "ada-chat"]),
    (LIZ, &["old-chat", "tablet-chat", "ada-chat"]),
    (ADA, &["ada-chat"]),
    (TABLET, &["tablet-chat"]),
];
const NOBODYS: [&str; 3] = ["old-chat", "tablet-chat", "ada-chat"];

async fn owner_of(home: &Household, id: &str) -> Option<String> {
    home.state
        .session_storage
        .get_session_identity(id)
        .await
        .unwrap()
        .profile_id
}

#[tokio::test]
async fn nobodys_conversation_is_read_by_the_members_and_the_device_it_began_on() {
    let Pond { home, .. } = pond().await;
    nobodys(&home).await;

    for (token, theirs) in READS {
        let (status, listed) = home
            .send(Method::GET, "/api/v1/sessions", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let mut ids: Vec<&str> = listed["sessions"]
            .as_array()
            .unwrap_or_else(|| panic!("no list in {listed}"))
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        ids.sort_unstable();
        let mut expected = theirs.to_vec();
        expected.sort_unstable();
        assert_eq!(ids, expected, "{token}'s list");

        for id in NOBODYS {
            let expected = match theirs.contains(&id) {
                true => StatusCode::OK,
                false => StatusCode::NOT_FOUND,
            };
            for path in ["/messages", "/user"] {
                let uri = format!("/api/v1/sessions/{id}{path}");
                let (status, body) = home.send(Method::GET, &uri, token, None).await;
                assert_eq!(status, expected, "{token} {path} of {id}: {body}");
            }
            let uri = format!("/api/v1/sessions/{id}");
            let title = Some(json!({"title": "Bins"}));
            let (status, body) = home.send(Method::PATCH, &uri, token, title).await;
            assert_eq!(status, expected, "{token} renames {id}: {body}");
        }
    }
}

#[tokio::test]
async fn a_guest_deletes_only_what_began_on_their_own_phone() {
    let Pond { home, .. } = pond().await;
    nobodys(&home).await;
    let delete = |id: &'static str, token: &'static str| {
        let home = &home;
        async move {
            let uri = format!("/api/v1/sessions/{id}");
            home.send(Method::DELETE, &uri, token, None).await.0
        }
    };

    for token in [ADA, TABLET] {
        assert_eq!(delete("old-chat", token).await, StatusCode::NOT_FOUND);
    }
    assert!(home
        .state
        .session_storage
        .get_session("old-chat")
        .await
        .is_ok());

    assert_eq!(delete("ada-chat", ADA).await, StatusCode::NO_CONTENT);
    assert_eq!(
        delete("ada-chat", ADA).await,
        StatusCode::NO_CONTENT,
        "deleting it twice is no error"
    );
}

/// Every route that runs a turn, asked to run it in `session`.
fn turns(session: &str) -> [(&'static str, Value); 4] {
    let asked = json!({"session_id": session, "message": "when do the bins go out?"});
    [
        ("/api/v1/chat", asked.clone()),
        ("/api/v1/chat/stream", asked.clone()),
        ("/api/v1/agent/chat/stream", asked),
        (
            "/api/v1/recipes/bins/run",
            json!({"session_id": session, "parameters": {}}),
        ),
    ]
}

/// Ada's own agent: a guest runs none but theirs, and a phone linked to nobody runs none.
async fn with_adas_recipe(home: &Household) {
    SqliteRecipeRepository::new(home.state.db.system.clone())
        .upsert(&AgentRecipe {
            id: "r-bins".into(),
            name: "bins".into(),
            description: "Bins".into(),
            yaml: "title: Bins\ndescription: bins\nprompt: when do the bins go out?\n".into(),
            active: true,
            created_at: chrono::Utc::now().to_rfc3339(),
            owner_profile_id: Some(home.ada.clone()),
            template: None,
        })
        .await
        .unwrap();
}

/// Whether `token` is shown Ada's agent, so that its run gets as far as the conversation.
fn runs_adas_recipe(token: &str, uri: &str) -> bool {
    token != TABLET || !uri.contains("/recipes/")
}

#[tokio::test]
async fn no_turn_runs_in_a_conversation_the_caller_may_not_read() {
    let Pond { home, agent } = pond().await;
    nobodys(&home).await;
    with_adas_recipe(&home).await;
    conversation(&home, "liz-chat", Some("Liz's phone")).await;
    identify(
        &home,
        "liz-chat",
        &home.liz,
        IdentificationSource::PairedDevice,
    )
    .await;

    for (token, session) in [
        (ADA, "old-chat"),
        (ADA, "tablet-chat"),
        (ADA, "liz-chat"),
        (TABLET, "old-chat"),
        (TABLET, "ada-chat"),
        (TABLET, "liz-chat"),
        (JERRY, "liz-chat"),
    ] {
        for (uri, body) in turns(session) {
            let (status, answer) = home.send(Method::POST, uri, token, Some(body)).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{token} {uri} in {session}: {answer}"
            );
            let missing = match runs_adas_recipe(token, uri) {
                true => "Session not found",
                false => "Recipe 'bins' not found",
            };
            assert!(
                answer.to_string().contains(missing),
                "{token} {uri}: {answer}"
            );
        }
        let said = home.state.session_storage.get_messages(session).await;
        assert_eq!(said.unwrap().len(), 1, "{token} wrote into {session}");
    }
    assert!(
        agent.last_request().is_none(),
        "a refused turn reached the model"
    );

    // Controls: the device it began on, and a member.
    for (token, session) in [
        (TABLET, "tablet-chat"),
        (ADA, "ada-chat"),
        (LIZ, "old-chat"),
    ] {
        for (uri, body) in turns(session) {
            if !runs_adas_recipe(token, uri) {
                continue;
            }
            let (status, answer) = home.send(Method::POST, uri, token, Some(body)).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{token} {uri} in {session}: {answer}"
            );
            assert_eq!(agent.last_request().unwrap().session_id, session);
        }
    }
}

#[tokio::test]
async fn a_caller_begins_a_conversation_but_not_one_the_pond_writes_itself() {
    let Pond { home, agent } = pond().await;
    let lizs_thread = format!("goose-{}", home.liz);
    let ask = |session: String, token: &'static str| {
        let home = &home;
        async move {
            let body = json!({"session_id": session, "message": "hello"});
            home.send(Method::POST, "/api/v1/chat", token, Some(body))
                .await
        }
    };

    for token in [TABLET, ADA, JERRY] {
        for id in [lizs_thread.as_str(), "goose-household", "sched-morning"] {
            let (status, body) = ask(id.into(), token).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token} began {id}: {body}");
        }
    }
    assert!(agent.last_request().is_none());

    for (token, id) in [(TABLET, "from-the-tablet"), (ADA, "from-ada")] {
        for turn in ["first", "second"] {
            let (status, body) = ask(id.into(), token).await;
            assert_eq!(status, StatusCode::OK, "{token}'s {turn} turn: {body}");
        }
    }
    // Her own thread is hers to write in again after she cleared it.
    let (status, body) = ask(lizs_thread.clone(), LIZ).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(owner_of(&home, &lizs_thread).await, Some(home.liz.clone()));
}

/// Routes that name a conversation without being a turn in it.
fn looks(session: &str) -> [String; 5] {
    [
        format!("/api/v1/proposals?session_id={session}"),
        format!("/api/v1/context/sources?session_id={session}"),
        format!("/api/v1/context/items?session_id={session}"),
        format!("/api/v1/suggestions?session_id={session}"),
        format!("/api/v1/reminders?session_id={session}"),
    ]
}

#[tokio::test]
async fn looking_never_makes_a_conversation_the_callers() {
    let Pond { home, .. } = pond().await;
    nobodys(&home).await;

    for token in [JERRY, LIZ, ADA] {
        for id in NOBODYS {
            for uri in looks(id) {
                home.send(Method::GET, &uri, token, None).await;
            }
            let uri = format!("/api/v1/sessions/{id}/messages");
            home.send(Method::GET, &uri, token, None).await;
            assert_eq!(owner_of(&home, id).await, None, "{token} took {id}");
        }
    }

    // Control: talking in it does, so what is said there is remembered as theirs.
    let body = json!({"session_id": "old-chat", "message": "hello"});
    let (status, _) = home
        .send(Method::POST, "/api/v1/chat", LIZ, Some(body))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(owner_of(&home, "old-chat").await, Some(home.liz.clone()));
}

/// Who `/proposals` takes the caller for, or `None` when it can't tell.
async fn taken_for(home: &Household, token: &str, session: &str) -> Option<String> {
    let uri = format!("/api/v1/proposals?session_id={session}");
    let (status, body) = home.send(Method::GET, &uri, token, None).await;
    match status {
        StatusCode::OK => body["profile_id"].as_str().map(str::to_owned),
        _ => {
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
            None
        }
    }
}

#[tokio::test]
async fn only_a_face_on_a_shared_screen_says_who_is_there() {
    let Pond { home, .. } = pond().await;
    use IdentificationSource::{Explicit, Face, PairedDevice, Voice};

    // Liz's conversations, however they came to be hers, begun on her own phone.
    for (id, source) in [("phone-paired", PairedDevice), ("phone-face", Face)] {
        conversation(&home, id, Some("Liz's phone")).await;
        identify(&home, id, &home.liz, source).await;
        assert_eq!(taken_for(&home, TABLET, id).await, None, "{id}");
        let hers = taken_for(&home, LIZ, id).await;
        assert_eq!(hers.as_deref(), Some(home.liz.as_str()));
        let adas = taken_for(&home, ADA, id).await;
        assert_eq!(adas.as_deref(), Some(home.ada.as_str()), "her own device");
    }

    // Begun on the tablet: what a camera proved, not what the tablet said. Only the room
    // writes a voice, never in a screen's conversation, so one here is no proof.
    for (id, source, believed) in [
        ("tablet-face", Face, true),
        ("tablet-voice", Voice, false),
        ("tablet-explicit", Explicit, false),
        ("tablet-paired", PairedDevice, false),
    ] {
        conversation(&home, id, Some("Kitchen tablet")).await;
        identify(&home, id, &home.liz, source).await;
        let expected = believed.then_some(home.liz.as_str());
        let there = taken_for(&home, TABLET, id).await;
        assert_eq!(there.as_deref(), expected, "{id}");

        let body = json!({"session_id": id, "message": "what's on today?"});
        let (status, answer) = home
            .send(Method::POST, "/api/v1/chat", TABLET, Some(body))
            .await;
        let expected = match believed {
            true => StatusCode::OK,
            false => StatusCode::NOT_FOUND,
        };
        assert_eq!(status, expected, "{id}: {answer}");
    }
}

/// A tablet that says Liz is using it is still nobody's, in its own conversation too.
#[tokio::test]
async fn saying_who_is_there_gives_a_shared_screen_nothing_of_theirs() {
    let Pond { home, .. } = pond().await;
    conversation(&home, "tablet-chat", Some("Kitchen tablet")).await;
    let body = json!({"profile_id": home.liz});
    let uri = "/api/v1/sessions/tablet-chat/user";
    home.send(Method::PUT, uri, TABLET, Some(body)).await;

    assert_eq!(taken_for(&home, TABLET, "tablet-chat").await, None);
    let source = json!({"kind": "camera", "provider": "door", "session_id": "tablet-chat"});
    let (status, body) = home
        .send(
            Method::POST,
            "/api/v1/context/sources",
            TABLET,
            Some(source),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn a_guest_hears_what_the_room_is_doing_but_nothing_said_there() {
    let room = Arc::new(MockRoomVoice::default().heard(LastHeard {
        profile_id: "p-jerry".into(),
        name: "Jerry".into(),
        at: "2026-12-22T09:00:00Z".into(),
    }));
    let voice = room.clone();
    let home = household_with(|state| state.room_voice = Some(voice)).await;

    for (token, told) in [(JERRY, true), (LIZ, true), (ADA, false), (TABLET, false)] {
        let (status, body) = home
            .send(Method::GET, "/api/v1/voice/room", token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["enabled"], true, "{body}");
        assert_eq!(body.to_string().contains("Jerry"), told, "{token}: {body}");
        assert_eq!(
            body["session_id"].as_str(),
            told.then_some("room-session"),
            "{token}: {body}"
        );
    }

    for (token, told) in [(LIZ, true), (ADA, false), (TABLET, false)] {
        let request = Request::builder()
            .uri("/api/v1/voice/room/events")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = home.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        // The subscription is made when the stream is first polled.
        let short = std::time::Duration::from_millis(50);
        let _ = tokio::time::timeout(short, stream.next()).await;
        room.send(WorkflowEvent::Transcript {
            text: "book the clinic".into(),
        });
        room.send(WorkflowEvent::StateChanged {
            state: WorkflowState::Listen,
        });
        let mut heard = String::new();
        while let Ok(Some(Ok(bytes))) = tokio::time::timeout(short, stream.next()).await {
            heard.push_str(&String::from_utf8_lossy(&bytes));
        }
        assert!(heard.contains(r#""event":"state""#), "{token}: {heard}");
        assert_eq!(heard.contains("clinic"), told, "{token}: {heard}");
    }
}

/// Half a second of a tone, as a phone's voice note.
fn voice_note() -> Value {
    let samples: Vec<u8> = (0..8_000u32)
        .flat_map(|n| {
            let wave = (f64::from(n) * 440.0 * std::f64::consts::TAU / 16_000.0).sin();
            ((wave * 8_000.0) as i16).to_le_bytes()
        })
        .collect();
    let size = samples.len() as u32;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(16_000u32.to_le_bytes());
    wav.extend(32_000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    wav.extend(samples);
    json!([{
        "mime_type": "audio/wav",
        "data": base64::engine::general_purpose::STANDARD.encode(wav),
    }])
}

/// The check that lets a turn in runs before its recording is heard, which is time enough for the
/// conversation to become somebody else's.
#[tokio::test]
async fn a_conversation_taken_while_a_recording_is_heard_refuses_the_turn() {
    use IdentificationSource::{Explicit, PairedDevice};
    for uri in ["/api/v1/chat/stream", "/api/v1/agent/chat/stream"] {
        for (token, session, source) in [
            (TABLET, "tablet-chat", Explicit),
            (TABLET, "tablet-chat", PairedDevice),
            (JERRY, "old-chat", PairedDevice),
        ] {
            let agent = Arc::new(MockAgent::new());
            let engine: Arc<dyn Agent> = agent.clone();
            let liz: Arc<OnceLock<String>> = Arc::default();
            let named = liz.clone();
            let home = household_with(|state| {
                state.agent = engine;
                let storage = state.session_storage.clone();
                state.transcribe_audio = Some(Arc::new(move |_wav: Vec<u8>| {
                    if let Some(liz) = named.get() {
                        let hers = SessionIdentity {
                            profile_id: Some(liz.clone()),
                            source,
                            confidence: None,
                        };
                        tokio::runtime::Handle::current()
                            .block_on(storage.set_session_identity(session, &hers))?;
                    }
                    Ok("when do the bins go out?".into())
                }));
            })
            .await;
            nobodys(&home).await;
            let turn = |session: &str| {
                let body = json!({"session_id": session, "message": "", "audio": voice_note()});
                home.send(Method::POST, uri, token, Some(body))
            };

            // Control: heard the same way, with nobody taking it.
            let other = match token {
                TABLET => "from-the-tablet",
                _ => "from-jerry",
            };
            let (status, answer) = turn(other).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(agent.last_request().unwrap().session_id, other, "{answer}");

            liz.set(home.liz.clone()).unwrap();
            let (status, answer) = turn(session).await;
            assert_eq!(status, StatusCode::OK, "the stream had begun: {answer}");
            assert!(
                answer.to_string().contains("Session not found"),
                "{token} {uri} once {source:?}: {answer}"
            );
            assert_eq!(
                agent.last_request().unwrap().session_id,
                other,
                "{token} {uri}: the model was asked in Liz's conversation"
            );
            let said = home.state.session_storage.get_messages(session).await;
            assert_eq!(said.unwrap().len(), 1, "{token} wrote into {session}");
            assert_eq!(owner_of(&home, session).await, Some(home.liz.clone()));
        }
    }
}

/// `token`'s device, asking from the machine the pond runs on.
async fn send_here(home: &Household, uri: &str, token: &str) -> (StatusCode, String) {
    let here: std::net::SocketAddr = ([127, 0, 0, 1], 40_000).into();
    let request = Request::builder()
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .extension(ConnectInfo(here))
        .body(Body::empty())
        .unwrap();
    let response = home.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX);
    (
        status,
        String::from_utf8_lossy(&body.await.unwrap()).into_owned(),
    )
}

#[tokio::test]
async fn the_ponds_own_screen_reads_nobodys_even_while_its_main_member_is_a_guest() {
    let room: Arc<MockRoomVoice> = Arc::new(MockRoomVoice::default());
    let home = household_with(|state| state.room_voice = Some(room)).await;
    nobodys(&home).await;
    let uri = "/api/v1/sessions/old-chat/messages";
    let room = "/api/v1/voice/room";
    for primary in [&home.jerry, &home.ada] {
        home.state
            .settings_repo
            .set_key("primary_profile_id", primary.clone())
            .await
            .unwrap();
        assert_eq!(send_here(&home, uri, TABLET).await.0, StatusCode::OK);
        let heard = |body: &str| body.contains("room-session");
        assert!(heard(&send_here(&home, room, TABLET).await.1));
        assert!(!heard(&send_here(&home, room, ADA).await.1));
        // A guest's own phone is a guest's wherever it asks from.
        assert_eq!(send_here(&home, uri, ADA).await.0, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn in_a_home_of_one_an_unlinked_device_begins_the_cleared_thread_again() {
    let Pond { home, .. } = pond().await;
    let ask = |member: &str| {
        let body = json!({"session_id": format!("goose-{member}"), "message": "hello"});
        home.send(Method::POST, "/api/v1/chat", TABLET, Some(body))
    };
    assert_eq!(ask(&home.jerry).await.0, StatusCode::NOT_FOUND);

    for gone in [&home.liz, &home.ada] {
        home.state.profile_repo.delete(gone).await.unwrap();
    }
    assert_eq!(ask(&home.liz).await.0, StatusCode::NOT_FOUND);
    let (status, body) = ask(&home.jerry).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Left as nobody's, it would go to whoever joined the household next and wrote in it.
    let thread = format!("goose-{}", home.jerry);
    assert_eq!(owner_of(&home, &thread).await, Some(home.jerry.clone()));
}

/// A turn also waits for a quiet compaction to finish, just before the model reads the conversation.
#[tokio::test]
async fn a_conversation_taken_while_a_turn_waits_is_not_read_to_the_model() {
    for uri in [
        "/api/v1/chat",
        "/api/v1/chat/stream",
        "/api/v1/agent/chat/stream",
    ] {
        let Pond { home, agent } = pond().await;
        nobodys(&home).await;
        let pass = home.state.runs.quiet_passes().begin("tablet-chat", true);
        let body = json!({"session_id": "tablet-chat", "message": "when do the bins go out?"});
        let turn = home.send(Method::POST, uri, TABLET, Some(body));
        let taken = async {
            while pass.turns_waiting() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let paired = IdentificationSource::PairedDevice;
            identify(&home, "tablet-chat", &home.liz, paired).await;
            drop(pass);
        };
        let both = async { tokio::join!(turn, taken).0 };
        let (_, answer) = tokio::time::timeout(std::time::Duration::from_secs(20), both)
            .await
            .expect("the turn reached the wait");
        assert!(
            answer.to_string().contains("Session not found"),
            "{uri}: {answer}"
        );
        assert!(agent.last_request().is_none(), "{uri} asked the model");
        // Left there, a restart would find it unanswered and answer it as Liz.
        let since = chrono::Utc::now() - chrono::Duration::minutes(60);
        let cut = home.state.session_storage.cut_turns(since).await.unwrap();
        let left: Vec<_> = cut
            .iter()
            .filter(|c| c.text.contains("when do the bins"))
            .collect();
        assert!(left.is_empty(), "{uri} left its question behind");
    }
}

/// Liz's app lets go of a thread it is told is missing, and hers is only cleared.
#[tokio::test]
async fn a_member_the_pond_cannot_make_out_is_not_told_their_thread_is_missing() {
    let Pond { home, agent } = pond().await;
    let thread = format!("goose-{}", home.liz);
    sqlx::query("ALTER TABLE devices RENAME COLUMN profile_id TO profile_away")
        .execute(&home.state.db.system)
        .await
        .unwrap();
    for (uri, body) in turns(&thread).into_iter().take(3) {
        let (status, answer) = home.send(Method::POST, uri, LIZ, Some(body)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {answer}");
    }
    assert!(agent.last_request().is_none());
}

/// The pond keeps a run for a while after it ends, and its frames hold the answer.
#[tokio::test]
async fn nobody_follows_a_run_the_pond_began_once_its_conversation_is_deleted() {
    let Pond { home, .. } = pond().await;
    conversation(&home, "liz-chat", Some("Liz's phone")).await;
    let paired = IdentificationSource::PairedDevice;
    identify(&home, "liz-chat", &home.liz, paired).await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    let answered = pond_api::routes::answer_cut_turns(home.state.clone(), since).await;
    assert_eq!(answered, 1);

    let active = "/api/v1/sessions/liz-chat/active-run";
    let (status, run) = home.send(Method::GET, active, LIZ, None).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let frames = format!(
        "/api/v1/chat/runs/{}/events",
        run["run_id"].as_str().unwrap()
    );
    let follows = |token: &'static str| home.send(Method::GET, &frames, token, None);
    assert_eq!(follows(LIZ).await.0, StatusCode::OK);
    assert_eq!(follows(TABLET).await.0, StatusCode::NOT_FOUND);

    let uri = "/api/v1/sessions/liz-chat";
    let (status, body) = home.send(Method::DELETE, uri, LIZ, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    for token in [TABLET, ADA, JERRY] {
        let (status, body) = follows(token).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{token}: {body}");
    }
}

/// Told it is missing, an app lets go of a conversation, so a pond that can't look says that.
#[tokio::test]
async fn a_conversation_the_pond_cannot_look_up_is_not_called_missing() {
    let Pond { home, agent } = pond().await;
    conversation(&home, "liz-chat", Some("Liz's phone")).await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    let answered = pond_api::routes::answer_cut_turns(home.state.clone(), since).await;
    assert_eq!(answered, 1);
    let asked = agent.last_request().unwrap().message;
    sqlx::query("ALTER TABLE sessions RENAME TO sessions_away")
        .execute(&home.state.db.system)
        .await
        .unwrap();

    for path in ["messages", "active-run"] {
        let uri = format!("/api/v1/sessions/liz-chat/{path}");
        let (status, body) = home.send(Method::GET, &uri, LIZ, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
    }
    for (uri, mut body) in turns("liz-chat").into_iter().take(3) {
        body["message"] = json!("asked while it can't look");
        let (status, answer) = home.send(Method::POST, uri, LIZ, Some(body)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {answer}");
    }
    assert_eq!(agent.last_request().unwrap().message, asked, "nothing new");
}
