//! A phone keeps a message it could not deliver and sends it again under the same id. However
//! often it arrives, and whatever became of the first, the pond asks the model once.

#[path = "support/household.rs"]
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use futures::stream::BoxStream;
use futures::StreamExt;
use pond_api::routes::{answer_cut_turns, mark_cut_sends, tell_of_cut_sends};
use pond_core::mcp::mocks::mock_member_notifier::MockMemberNotifier;
use pond_core::mcp::mocks::mock_notification_sender::MockNotificationSender;
use pond_core::models::domain::message::{ChatMessage, Role};
use pond_core::models::ports::agent::{Agent, AgentRequest, AgentResponse, AgentStreamEvent};
use pond_core::user_data::domain::question::{QuestionDraft, QuestionOption};
use pond_core::user_data::domain::session::{
    ChatSend, IdentificationSource, SessionIdentity, SessionMessage,
};
use pond_infra::mock_handshake::MockHandshake;
use serde_json::{json, Value};
use support::{household_with, Household, ADA, JERRY, LIZ, TABLET};
use tokio::sync::Semaphore;
use tower::ServiceExt;

const CHAT: &str = "/api/v1/chat/stream";
const REPLY: &str = "The bins go out on Tuesday.";

/// Counts the turns it is given, and answers each once `answers` lets it.
struct CountingAgent {
    calls: AtomicUsize,
    answers: Arc<Semaphore>,
    fails: bool,
}

impl CountingAgent {
    fn ready() -> Arc<Self> {
        Self::with(Semaphore::MAX_PERMITS, false)
    }

    /// One that is still thinking until the test adds a permit.
    fn thinking() -> Arc<Self> {
        Self::with(0, false)
    }

    fn failing() -> Arc<Self> {
        Self::with(Semaphore::MAX_PERMITS, true)
    }

    /// One that fails only once the test adds a permit.
    fn failing_late() -> Arc<Self> {
        Self::with(0, true)
    }

    fn with(permits: usize, fails: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            answers: Arc::new(Semaphore::new(permits)),
            fails,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Agent for CountingAgent {
    async fn chat(&self, _: AgentRequest) -> anyhow::Result<AgentResponse> {
        anyhow::bail!("these tests only stream")
    }

    async fn chat_stream(
        &self,
        request: AgentRequest,
    ) -> anyhow::Result<BoxStream<'static, anyhow::Result<AgentStreamEvent>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fails {
            self.answers.acquire().await?.forget();
            anyhow::bail!("the model is out of memory");
        }
        let answers = self.answers.clone();
        let stream = async_stream::stream! {
            if let Ok(turn) = answers.acquire().await {
                turn.forget();
            }
            yield Ok(AgentStreamEvent::Text { content: REPLY.into() });
            yield Ok(AgentStreamEvent::Done {
                session_id: request.session_id,
                model_role: request.model_role,
                usage: None,
                stats: None,
            });
        };
        Ok(stream.boxed())
    }
}

async fn home_of(agent: &Arc<CountingAgent>) -> Household {
    let engine: Arc<dyn Agent> = agent.clone();
    household_with(|state| state.agent = engine).await
}

fn message(session: &str, id: &str) -> Value {
    json!({
        "session_id": session,
        "message": "when do the bins go out?",
        "resumable": true,
        "client_message_id": id,
    })
}

fn sent(id: &str) -> String {
    format!("/api/v1/chat/sends/{id}")
}

async fn post(home: &Household, token: &str, body: Value) -> (StatusCode, Value) {
    home.send(Method::POST, CHAT, token, Some(body)).await
}

async fn look(home: &Household, token: &str, id: &str) -> (StatusCode, Value) {
    home.send(Method::GET, &sent(id), token, None).await
}

async fn stop(home: &Household, token: &str, id: &str) -> (StatusCode, Value) {
    home.send(Method::DELETE, &sent(id), token, None).await
}

/// The repeat was refused, saying `state`.
fn assert_already_sent((status, body): (StatusCode, Value), state: &str) -> Value {
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_sent", "{body}");
    assert_eq!(body["state"], state, "{body}");
    body
}

async fn rows_of(home: &Household, session: &str) -> Vec<Role> {
    let kept = home.state.session_storage.get_messages(session).await;
    kept.unwrap().into_iter().map(|m| m.message.role).collect()
}

async fn until(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    let waited = async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), waited)
        .await
        .unwrap_or_else(|_| panic!("waited too long: {what}"));
}

/// Something said in `session` by nobody's turn, as another screen's message is before its own runs.
async fn said_behind(home: &Household, session: &str, id: &str) {
    let row = SessionMessage::new(
        id.into(),
        session.into(),
        ChatMessage::user("and the paper?"),
    );
    let storage = &home.state.session_storage;
    storage.add_message(session.into(), row).await.unwrap();
}

async fn ids_in(home: &Household, session: &str) -> Vec<String> {
    let kept = home.state.session_storage.get_messages(session).await;
    kept.unwrap().into_iter().map(|m| m.id).collect()
}

/// Sends `body` and lets go of the answer unread, as a phone that loses its connection does.
async fn send_and_drop(home: &Household, token: &str, body: Value) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(CHAT)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = home.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_message_sent_twice_asks_the_model_once() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;

    let (status, stream) = post(&home, JERRY, message("bins", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    let stream = stream.as_str().unwrap();
    assert!(stream.contains(REPLY), "{stream}");
    let saved = stream.find(r#""type":"message_saved""#).expect("saved");
    assert!(saved < stream.find(REPLY).unwrap(), "{stream}");
    assert!(stream.contains(r#""client_message_id":"m-1""#), "{stream}");

    let again = assert_already_sent(post(&home, JERRY, message("bins", "m-1")).await, "answered");
    assert_eq!(again["session_id"], "bins");
    assert_eq!(agent.calls(), 1);
    let rows = rows_of(&home, "bins").await;
    assert_eq!(rows.iter().filter(|role| **role == Role::User).count(), 1);

    let (status, now) = look(&home, JERRY, "m-1").await;
    assert_eq!(status, StatusCode::OK, "{now}");
    assert_eq!(now["state"], "answered");
    assert_eq!(now["user_message_id"], again["user_message_id"]);
    assert!(stream.contains(now["user_message_id"].as_str().unwrap()));
    let mut keys: Vec<&str> = now
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "batch_id",
            "client_message_id",
            "epoch",
            "run_id",
            "session_id",
            "state",
            "user_message_id",
        ]
    );

    // With no id, the same words sent twice are two messages, and neither is told it was saved.
    let unnamed = json!({"session_id": "bins", "message": "and the paper?", "resumable": true});
    for turns in 2..=3 {
        let (status, stream) = post(&home, JERRY, unnamed.clone()).await;
        assert_eq!(status, StatusCode::OK, "{stream}");
        assert!(!stream.as_str().unwrap().contains("message_saved"));
        assert_eq!(agent.calls(), turns);
    }
}

#[tokio::test]
async fn two_at_once_ask_the_model_once() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let (one, other) = tokio::join!(
        post(&home, JERRY, message("bins", "m-1")),
        post(&home, JERRY, message("bins", "m-1")),
    );
    let mut statuses = [one.0, other.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(agent.calls(), 1);
}

#[tokio::test]
async fn a_phone_that_lost_the_first_answer_finds_its_run() {
    let agent = CountingAgent::thinking();
    let home = home_of(&agent).await;
    send_and_drop(&home, JERRY, message("bins", "m-1")).await;
    until("the run is asked", async || agent.calls() == 1).await;

    let (status, now) = look(&home, JERRY, "m-1").await;
    assert_eq!(status, StatusCode::OK, "{now}");
    assert_eq!(now["state"], "running", "{now}");
    assert_already_sent(post(&home, JERRY, message("bins", "m-1")).await, "running");

    agent.answers.add_permits(1);
    let frames = format!(
        "/api/v1/chat/runs/{}/events?after_seq=0&epoch={}",
        now["run_id"].as_str().unwrap(),
        now["epoch"].as_str().unwrap()
    );
    let (status, replay) = home.send(Method::GET, &frames, JERRY, None).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert!(replay.as_str().unwrap().contains(REPLY), "{replay}");
    assert_eq!(agent.calls(), 1);
}

/// The home as a pond started again finds it: the same database and phones, and none of its runs.
async fn restarted(
    home: &Household,
    agent: &Arc<CountingAgent>,
    members: &Arc<MockMemberNotifier>,
) -> Household {
    let engine: Arc<dyn Agent> = agent.clone();
    let told = members.clone();
    let old = home.state.clone();
    household_with(|state| {
        state.agent = engine;
        state.db = old.db.clone();
        state.session_storage = old.session_storage.clone();
        state.profile_repo = old.profile_repo.clone();
        state.device_registry = old.device_registry.clone();
        state.settings_repo = old.settings_repo.clone();
        state.handshake = old.handshake.clone();
        state.notification_sender = Some(Arc::new(MockNotificationSender::new()));
        state.member_notifier = Some(told);
    })
    .await
}

fn interruptions(members: &MockMemberNotifier) -> Vec<String> {
    let sent = members.sent().into_iter();
    sent.filter(|(_, notice)| notice.title == "Goose was interrupted")
        .map(|(_, notice)| notice.id)
        .collect()
}

/// What the cut turn had already done is not known, so only the person may ask for it again.
#[tokio::test]
async fn a_restart_marks_a_message_with_an_id_and_does_not_run_it_again() {
    let before = CountingAgent::thinking();
    let home = home_of(&before).await;
    send_and_drop(&home, JERRY, message("bins", "m-1")).await;
    let unnamed = json!({"session_id": "paper", "message": "and the paper?", "resumable": true});
    send_and_drop(&home, JERRY, unnamed).await;
    until("both are asked", async || before.calls() == 2).await;

    assert!(
        mark_cut_sends(&home.state).await.is_empty(),
        "a turn still running here was not cut"
    );
    let after = CountingAgent::ready();
    let members = Arc::new(MockMemberNotifier::new().with_devices(&home.jerry, &["a-phone"]));
    let restarted = restarted(&home, &after, &members).await;
    let cut = mark_cut_sends(&restarted.state).await;
    assert_eq!(cut.len(), 1, "{cut:?}");
    assert!(
        interruptions(&members).is_empty(),
        "told only once asked to"
    );
    tell_of_cut_sends(&restarted.state, cut).await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    assert_eq!(
        answer_cut_turns(restarted.state.clone(), since).await,
        1,
        "only the message with no id is answered again"
    );
    assert_eq!(after.calls(), 1);
    assert_eq!(rows_of(&home, "paper").await.last(), Some(&Role::Assistant));

    let kept = home.state.session_storage.get_messages("bins").await;
    let kept = kept.unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].note.as_ref().is_some_and(|note| note.interrupted));
    assert_eq!(
        interruptions(&members),
        [format!("cut-turn-{}", kept[0].id)]
    );

    assert!(mark_cut_sends(&restarted.state).await.is_empty(), "once");
    assert_eq!(answer_cut_turns(restarted.state.clone(), since).await, 0);
    let again = post(&restarted, JERRY, message("bins", "m-1")).await;
    let again = assert_already_sent(again, "unanswered");
    assert_eq!(again["run_id"], Value::Null, "{again}");
    assert_eq!(after.calls(), 1);
}

/// The phone may send what it had queued before anyone looks for what was cut.
#[tokio::test]
async fn every_cut_message_is_marked_and_its_conversation_told_of_once() {
    let before = CountingAgent::thinking();
    let home = home_of(&before).await;
    for (calls, id) in [(1, "m-1"), (2, "m-2")] {
        send_and_drop(&home, JERRY, message("bins", id)).await;
        until("it is asked", async || before.calls() == calls).await;
    }
    said_behind(&home, "bins", "behind").await;

    let after = CountingAgent::ready();
    let members = Arc::new(MockMemberNotifier::new().with_devices(&home.jerry, &["a-phone"]));
    let restarted = restarted(&home, &after, &members).await;
    let cut = mark_cut_sends(&restarted.state).await;
    tell_of_cut_sends(&restarted.state, cut).await;

    let kept = home.state.session_storage.get_messages("bins").await;
    let marks: Vec<bool> = kept
        .unwrap()
        .iter()
        .map(|m| m.note.as_ref().is_some_and(|note| note.interrupted))
        .collect();
    assert_eq!(marks, [true, true, false]);
    let ids = ids_in(&home, "bins").await;
    assert_eq!(interruptions(&members), [format!("cut-turn-{}", ids[1])]);
}

#[tokio::test]
async fn a_message_the_model_failed_on_is_not_called_cut_by_a_restart() {
    let agent = CountingAgent::failing();
    let home = home_of(&agent).await;
    let (status, stream) = post(&home, JERRY, message("bins", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(stream.to_string().contains("message_saved"), "{stream}");
    assert!(stream.to_string().contains("out of memory"), "{stream}");
    let storage = &home.state.session_storage;
    until("its turn is marked as ended", async || {
        storage.cut_sends().await.unwrap().is_empty()
    })
    .await;

    let members = Arc::new(MockMemberNotifier::new());
    let restarted = restarted(&home, &CountingAgent::ready(), &members).await;
    assert!(mark_cut_sends(&restarted.state).await.is_empty());
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    assert_eq!(answer_cut_turns(restarted.state.clone(), since).await, 0);
    let kept = storage.get_messages("bins").await.unwrap();
    assert!(kept.len() == 1 && kept[0].note.is_none(), "{kept:?}");
    let (_, now) = look(&restarted, JERRY, "m-1").await;
    assert_eq!(now["state"], "unanswered", "{now}");
}

#[tokio::test]
async fn a_message_stopped_before_it_arrives_never_runs() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    for _ in 0..2 {
        let (status, body) = stop(&home, JERRY, "m-1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "removed", "{body}");
    }
    assert_already_sent(post(&home, JERRY, message("bins", "m-1")).await, "removed");
    assert_eq!(agent.calls(), 0);
    let made = home.state.session_storage.get_session("bins").await;
    assert!(made.is_err(), "a repeat began a conversation");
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

#[tokio::test(flavor = "multi_thread")]
async fn a_voice_note_stopped_while_it_is_being_heard_never_runs() {
    let agent = CountingAgent::ready();
    let engine: Arc<dyn Agent> = agent.clone();
    let hearing = Arc::new(AtomicUsize::new(0));
    let began = hearing.clone();
    let (heard, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let home = household_with(|state| {
        state.agent = engine;
        state.transcribe_audio = Some(Arc::new(move |_wav: Vec<u8>| {
            began.fetch_add(1, Ordering::SeqCst);
            wait.lock().unwrap().recv_timeout(Duration::from_secs(20))?;
            Ok("when do the bins go out?".into())
        }));
    })
    .await;
    let mut body = message("bins", "m-1");
    body["message"] = json!("");
    body["audio"] = voice_note();

    let stopping = async {
        until("the note is being heard", async || {
            hearing.load(Ordering::SeqCst) == 1
        })
        .await;
        let (status, now) = look(&home, JERRY, "m-1").await;
        assert_eq!(status, StatusCode::OK, "{now}");
        assert_eq!(now["state"], "starting", "{now}");
        let (status, now) = stop(&home, JERRY, "m-1").await;
        assert_eq!(status, StatusCode::OK, "{now}");
        assert_eq!(now["state"], "removed", "{now}");
        heard.send(()).unwrap();
    };
    let ((status, stream), ()) = tokio::join!(post(&home, JERRY, body), stopping);
    assert_eq!(status, StatusCode::OK, "{stream}");
    let stream = stream.as_str().unwrap();
    assert!(stream.contains(r#""type":"cancelled""#), "{stream}");
    assert!(stream.contains(r#""interrupted":true"#), "{stream}");
    assert!(stream.contains(r#""user_message_id":null"#), "{stream}");
    assert!(!stream.contains("message_saved"), "{stream}");
    assert_eq!(agent.calls(), 0);
    assert!(rows_of(&home, "bins").await.is_empty());
}

#[tokio::test]
async fn stopping_a_message_by_its_id_stops_its_run() {
    let agent = CountingAgent::thinking();
    let home = home_of(&agent).await;
    send_and_drop(&home, JERRY, message("bins", "m-1")).await;
    until("the run is asked", async || agent.calls() == 1).await;

    let (status, body) = stop(&home, JERRY, "m-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until("the run ends", async || {
        look(&home, JERRY, "m-1").await.1["state"] == "removed"
    })
    .await;
    // Room to answer, so a second turn would be seen to.
    agent.answers.add_permits(9);
    assert_already_sent(post(&home, JERRY, message("bins", "m-1")).await, "removed");
    assert_eq!(agent.calls(), 1);
}

#[tokio::test]
async fn a_stopped_message_goes_though_the_model_then_fails() {
    let agent = CountingAgent::failing_late();
    let home = home_of(&agent).await;
    let stopping = async {
        until("the model is asked", async || agent.calls() == 1).await;
        let (status, now) = stop(&home, JERRY, "m-1").await;
        assert_eq!(status, StatusCode::OK, "{now}");
        agent.answers.add_permits(1);
    };
    let ((_, stream), ()) = tokio::join!(post(&home, JERRY, message("bins", "m-1")), stopping);
    let stream = stream.to_string();
    assert!(stream.contains("cancelled"), "{stream}");
    assert!(!stream.contains("out of memory"), "{stream}");
    assert!(ids_in(&home, "bins").await.is_empty());
    let (_, now) = look(&home, JERRY, "m-1").await;
    assert_eq!(now["state"], "removed", "{now}");
}

/// Answering the first conversation again takes a while, and the second may be written to meanwhile.
#[tokio::test]
async fn a_cut_turn_somebody_wrote_behind_is_left_with_what_they_wrote() {
    let before = CountingAgent::thinking();
    let home = home_of(&before).await;
    for (calls, session) in [(1, "bins"), (2, "paper")] {
        let unnamed = json!({"session_id": session, "message": "and this?", "resumable": true});
        send_and_drop(&home, JERRY, unnamed).await;
        until("it is asked", async || before.calls() == calls).await;
    }

    let after = CountingAgent::thinking();
    let members = Arc::new(MockMemberNotifier::new());
    let restarted = restarted(&home, &after, &members).await;
    let since = chrono::Utc::now() - chrono::Duration::minutes(60);
    let writing = async {
        until("the first is asked again", async || after.calls() == 1).await;
        for session in ["bins", "paper"] {
            said_behind(&home, session, &format!("behind-{session}")).await;
        }
        after.answers.add_permits(9);
    };
    let (answered, ()) = tokio::join!(answer_cut_turns(restarted.state.clone(), since), writing);

    assert_eq!(answered, 1, "the other is no longer the last word");
    for session in ["bins", "paper"] {
        let kept = ids_in(&home, session).await;
        assert!(kept.contains(&format!("behind-{session}")), "{kept:?}");
    }
}

/// Nothing keeps a second screen from writing while the first turn still waits.
#[tokio::test]
async fn stopping_a_message_leaves_what_was_saved_behind_it() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let pass = home.state.runs.quiet_passes().begin("bins", true);
    let stopping = async {
        until("the turn waits", async || pass.turns_waiting() > 0).await;
        said_behind(&home, "bins", "behind").await;
        let (status, now) = stop(&home, JERRY, "m-1").await;
        assert_eq!(status, StatusCode::OK, "{now}");
        assert_eq!(now["state"], "starting", "{now}");
        drop(pass);
    };
    let ((status, stream), ()) = tokio::join!(post(&home, JERRY, message("bins", "m-1")), stopping);
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(stream.to_string().contains("cancelled"), "{stream}");

    assert_eq!(ids_in(&home, "bins").await, ["behind"]);
    let (_, now) = look(&home, JERRY, "m-1").await;
    assert_eq!(now["state"], "removed", "{now}");
}

#[tokio::test]
async fn a_repeat_does_not_bring_back_a_deleted_conversation() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    assert_eq!(
        post(&home, JERRY, message("bins", "m-1")).await.0,
        StatusCode::OK
    );
    let (status, body) = home
        .send(Method::DELETE, "/api/v1/sessions/bins", JERRY, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let gone = assert_already_sent(post(&home, JERRY, message("bins", "m-1")).await, "removed");
    assert_eq!(gone["run_id"], Value::Null, "{gone}");
    assert_eq!(agent.calls(), 1);
    let made = home.state.session_storage.get_session("bins").await;
    assert!(made.is_err(), "the repeat made the conversation again");
}

/// A turn of Jerry's in `trip` waiting on a question; it ends with what it was answered.
async fn asking_in_trip(home: &Household) -> tokio::task::JoinHandle<anyhow::Result<String>> {
    let first = json!({"session_id": "trip", "message": "plan a trip", "resumable": true});
    assert_eq!(post(home, JERRY, first).await.0, StatusCode::OK);
    let (state, member) = (home.state.clone(), home.jerry.clone());
    let asking = tokio::spawn(async move {
        let draft = QuestionDraft {
            header: "Dates".into(),
            text: "Which days suit you?".into(),
            options: vec![
                QuestionOption::new("12-15 Dec", "A long weekend"),
                QuestionOption::new("19-22 Dec", "Before the holidays"),
            ],
            ..QuestionDraft::default()
        };
        let now = chrono::Utc::now();
        let desk = &state.engine.desk;
        desk.ask(&member, "trip", vec![draft], false, now).await
    });
    let desk = &home.state.engine.desk;
    // Waited on before it is stored, and only a stored one can be answered.
    until("a turn waits on the question", async || {
        match desk.waiting_batch("trip") {
            Some(batch) => desk.repo().batch_unanswered(&batch).await.unwrap(),
            None => false,
        }
    })
    .await;
    asking
}

#[tokio::test]
async fn words_that_answered_a_question_do_not_become_a_turn_when_sent_again() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let asking = asking_in_trip(&home).await;
    let rows = rows_of(&home, "trip").await.len();

    let (status, stream) = post(&home, JERRY, message("trip", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(
        stream.as_str().unwrap().contains("question_answered"),
        "{stream}"
    );
    asking.await.unwrap().unwrap();

    let again = post(&home, JERRY, message("trip", "m-1")).await;
    let again = assert_already_sent(again, "question_answered");
    assert!(again["batch_id"].is_string(), "{again}");
    assert_eq!(agent.calls(), 1);
    assert_eq!(rows_of(&home, "trip").await.len(), rows);
}

async fn records(home: &Household) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM chat_sends")
        .fetch_one(&home.state.db.system)
        .await
        .unwrap()
}

#[tokio::test]
async fn words_answer_a_question_though_the_phone_hangs_up_part_way() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let asking = asking_in_trip(&home).await;

    let mut sending = Box::pin(post(&home, JERRY, message("trip", "m-1")));
    // Polled by hand, to let go of it as soon as its id is recorded.
    while futures::poll!(sending.as_mut()).is_pending() && records(&home).await == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    drop(sending);

    let heard = tokio::time::timeout(Duration::from_secs(20), asking)
        .await
        .expect("the waiting turn was never answered");
    let heard = heard.unwrap().unwrap();
    assert!(heard.contains("when do the bins go out?"), "{heard}");
    until("the message is let go", async || {
        look(&home, JERRY, "m-1").await.1["state"] == "question_answered"
    })
    .await;
    assert_eq!(agent.calls(), 1);
}

/// A pond that stopped between recording the words and keeping them as an answer.
#[tokio::test]
async fn words_recorded_as_an_answer_nobody_kept_can_be_sent_again() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let asking = asking_in_trip(&home).await;
    let phone: String = sqlx::query_scalar("SELECT id FROM devices WHERE name = ?")
        .bind("Jerry's phone")
        .fetch_one(&home.state.db.system)
        .await
        .unwrap();
    for id in ["looked-at", "sent", "stopped"] {
        let lost = ChatSend {
            device_id: phone.clone(),
            client_message_id: id.into(),
            session_id: Some("trip".into()),
            message_id: None,
            run_id: None,
            batch_id: home.state.engine.desk.waiting_batch("trip"),
        };
        let storage = &home.state.session_storage;
        assert!(storage.claim_send(&lost).await.unwrap());
    }

    let (status, body) = look(&home, JERRY, "looked-at").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = stop(&home, JERRY, "stopped").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "removed", "{body}");

    let (status, stream) = post(&home, JERRY, message("trip", "sent")).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(stream.to_string().contains("question_answered"), "{stream}");
    let heard = asking.await.unwrap().unwrap();
    assert!(heard.contains("when do the bins go out?"), "{heard}");
}

#[tokio::test]
async fn a_message_refused_before_it_is_saved_can_be_sent_again() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let mut broken = message("bins", "m-1");
    broken["images"] = json!([{"data": "AAAA", "mime_type": "image/png"}]);
    let (status, body) = post(&home, JERRY, broken).await;
    assert!(status.is_client_error(), "{status}: {body}");
    assert_ne!(body["code"], "already_sent", "{body}");

    let (status, body) = look(&home, JERRY, "m-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "unknown_send", "{body}");
    let (status, body) = post(&home, JERRY, message("bins", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(agent.calls(), 1);
}

/// A turn waits for a quiet compaction after its message is saved, which is time enough for the
/// conversation to become somebody else's.
#[tokio::test]
async fn a_message_taken_back_gives_its_id_back() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let first = json!({"session_id": "kitchen", "message": "hello", "resumable": true});
    assert_eq!(post(&home, TABLET, first).await.0, StatusCode::OK);

    let pass = home.state.runs.quiet_passes().begin("kitchen", true);
    let taken = async {
        until("the turn waits", async || pass.turns_waiting() > 0).await;
        // Saved, and still the pond's to refuse: nobody is told otherwise.
        let (_, now) = look(&home, TABLET, "m-1").await;
        assert_eq!(now["state"], "starting", "{now}");
        said_behind(&home, "kitchen", "behind").await;
        let hers = SessionIdentity {
            profile_id: Some(home.liz.clone()),
            source: IdentificationSource::PairedDevice,
            confidence: None,
        };
        let storage = &home.state.session_storage;
        storage
            .set_session_identity("kitchen", &hers)
            .await
            .unwrap();
        drop(pass);
    };
    let ((_, stream), ()) = tokio::join!(post(&home, TABLET, message("kitchen", "m-1")), taken);
    assert!(stream.to_string().contains("Session not found"), "{stream}");
    assert!(!stream.to_string().contains("message_saved"), "{stream}");
    assert_eq!(agent.calls(), 1);
    let left = home.state.session_storage.get_messages("kitchen").await;
    let left = left.unwrap();
    assert_eq!(left.last().map(|m| m.id.as_str()), Some("behind"));
    let asked = left.iter().filter(|m| m.message.role == Role::User).count();
    assert_eq!(asked, 2, "the refused question is gone: {left:?}");
    let (status, body) = look(&home, TABLET, "m-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn an_id_is_its_own_devices_alone() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let (status, body) = post(&home, JERRY, message("bins", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = look(&home, LIZ, "m-1").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "unknown_send", "{body}");
    let (status, body) = post(&home, LIZ, message("lizs-bins", "m-1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(agent.calls(), 2);

    // An id opens no conversation its sender could not name before.
    let (status, body) = post(&home, ADA, message("bins", "m-2")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(look(&home, ADA, "m-2").await.0, StatusCode::NOT_FOUND);
    assert_eq!(agent.calls(), 2);
}

#[tokio::test]
async fn an_id_the_pond_cannot_keep_is_refused_by_name() {
    let agent = CountingAgent::ready();
    let home = home_of(&agent).await;
    let refused = |(status, body): (StatusCode, Value), code: &str| {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], code, "{body}");
    };
    let too_long = "m".repeat(256);
    for bad in ["", "two words", too_long.as_str()] {
        let answer = post(&home, JERRY, message("bins", bad)).await;
        refused(answer, "invalid_client_message_id");
    }
    refused(
        look(&home, JERRY, "two%20words").await,
        "invalid_client_message_id",
    );
    refused(
        stop(&home, JERRY, "two%20words").await,
        "invalid_client_message_id",
    );

    let mut attached = message("bins", "m-1");
    attached["resumable"] = json!(false);
    let answer = post(&home, JERRY, attached).await;
    refused(answer, "client_message_id_needs_resumable");
    for uri in ["/api/v1/chat", "/api/v1/agent/chat/stream"] {
        let body = Some(message("bins", "m-1"));
        let answer = home.send(Method::POST, uri, JERRY, body).await;
        refused(answer, "client_message_id_unsupported");
    }

    // A token with no device behind it.
    let tokens = MockHandshake::new();
    tokens.add_valid_token("nobodys-token".into()).await;
    let engine: Arc<dyn Agent> = agent.clone();
    let home = household_with(|state| {
        state.agent = engine;
        state.handshake = Arc::new(tokens);
    })
    .await;
    let needs = "client_message_id_needs_device";
    refused(
        post(&home, "nobodys-token", message("bins", "m-1")).await,
        needs,
    );
    refused(look(&home, "nobodys-token", "m-1").await, needs);
    refused(stop(&home, "nobodys-token", "m-1").await, needs);
    assert_eq!(agent.calls(), 0);
}
