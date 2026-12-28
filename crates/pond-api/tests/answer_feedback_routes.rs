//! A member's votes on answers, and whether the tools behind an answer worked: kept for that
//! member alone, theirs to read and erase, and gone with them. Jerry is the owner, Liz a member,
//! Ada a guest, and the tablet nobody's.

#[path = "support/household.rs"]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use futures::stream::BoxStream;
use futures::StreamExt;
use pond_core::models::domain::message::ChatMessage;
use pond_core::models::ports::agent::{Agent, AgentRequest, AgentResponse, AgentStreamEvent};
use pond_core::user_data::domain::session::SessionMessage;
use serde_json::{json, Value};
use support::{household, household_with, Household, ADA, JERRY, LIZ, TABLET};

const MINE: &str = "/api/v1/me/feedback";

/// Reads the weather, fails to switch a lamp, and answers.
#[derive(Default)]
struct OneOfTwoFails {
    /// Never finish, so the turn can be stopped part way.
    holds: bool,
    /// The model goes away after the tools have run, as goose reports it: an event, not an `Err`.
    gives_up: bool,
    /// Everything it had to say has been taken in.
    said_it_all: AtomicBool,
}

struct Engine(Arc<OneOfTwoFails>);

#[async_trait]
impl Agent for Engine {
    async fn chat(&self, _: AgentRequest) -> anyhow::Result<AgentResponse> {
        anyhow::bail!("these tests only stream")
    }

    async fn chat_stream(
        &self,
        request: AgentRequest,
    ) -> anyhow::Result<BoxStream<'static, anyhow::Result<AgentStreamEvent>>> {
        let script = self.0.clone();
        let stream = async_stream::stream! {
            for (id, tool, failed) in [
                ("c1", "giap-weather__get_current_weather", false),
                ("c2", "giap-device__set_device", true),
            ] {
                yield Ok(AgentStreamEvent::ToolResult {
                    id: id.into(),
                    tool: tool.into(),
                    content: "words".into(),
                    card: None,
                    keep: None,
                    outcome: None,
                    failed,
                });
            }
            yield Ok(AgentStreamEvent::Text { content: "It is dry.".into() });
            script.said_it_all.store(true, Ordering::SeqCst);
            if script.holds {
                std::future::pending::<()>().await;
            }
            if script.gives_up {
                yield Ok(AgentStreamEvent::Error { content: "the model went away".into() });
            }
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

async fn home_of(script: &Arc<OneOfTwoFails>) -> Household {
    let engine: Arc<dyn Agent> = Arc::new(Engine(script.clone()));
    household_with(|state| state.agent = engine).await
}

/// Liz asks in `beans`, under an id her phone may send again.
async fn ask(home: &Household) -> (StatusCode, Value) {
    let body = json!({
        "session_id": "beans",
        "message": "is it dry, and is the lamp on?",
        "resumable": true,
        "client_message_id": "m-1",
    });
    home.send(Method::POST, "/api/v1/chat/stream", LIZ, Some(body))
        .await
}

/// The `done` frame of a finished stream.
fn done(stream: &Value) -> Value {
    stream
        .as_str()
        .expect("an event stream")
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data:")?).ok())
        .find(|frame| frame["done"] == true)
        .expect("a done frame")
}

async fn outcomes(home: &Household) -> Vec<(String, String, bool)> {
    sqlx::query_as("SELECT message_id, tool, worked FROM tool_outcomes ORDER BY call_id")
        .fetch_all(&home.state.db.system)
        .await
        .unwrap()
}

/// A conversation that is nobody's, holding one answer.
async fn open_answer(home: &Household) {
    let storage = &home.state.session_storage;
    storage.create_session("open".into()).await.unwrap();
    let answer = SessionMessage::new(
        "a1".into(),
        "open".into(),
        ChatMessage::assistant("The gate is shut."),
    );
    storage.add_message("open".into(), answer).await.unwrap();
}

async fn vote(home: &Household, token: &str, liked: Value) -> (StatusCode, Value) {
    home.send(
        Method::PUT,
        "/api/v1/sessions/open/messages/a1/feedback",
        token,
        Some(json!({"liked": liked})),
    )
    .await
}

/// The `liked` the reader is shown on the one answer; the key must be there.
async fn shown(home: &Household, token: &str) -> Value {
    let (status, body) = home
        .send(Method::GET, "/api/v1/sessions/open/messages", token, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = body["messages"][0].as_object().expect("one message");
    row.get("liked").expect("always sent").clone()
}

async fn mine(home: &Household, method: Method, token: &str) -> Value {
    let (status, body) = home.send(method, MINE, token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn each_member_reads_changes_and_erases_only_their_own_votes() {
    let home = household().await;
    open_answer(&home).await;
    assert_eq!(shown(&home, LIZ).await, Value::Null);

    assert_eq!(
        vote(&home, LIZ, json!(true)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(shown(&home, LIZ).await, true);
    assert_eq!(shown(&home, JERRY).await, Value::Null, "not even the owner");

    assert_eq!(
        vote(&home, JERRY, json!(false)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(shown(&home, LIZ).await, true, "his vote is not hers");

    let one = json!({"votes": 1, "tool_outcomes": 0});
    let none = json!({"votes": 0, "tool_outcomes": 0});
    assert_eq!(mine(&home, Method::GET, LIZ).await, one);
    assert_eq!(mine(&home, Method::DELETE, LIZ).await, one);
    assert_eq!(mine(&home, Method::GET, LIZ).await, none);
    assert_eq!(shown(&home, LIZ).await, Value::Null, "the answer stays");
    assert_eq!(shown(&home, JERRY).await, false);

    assert_eq!(
        vote(&home, JERRY, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(mine(&home, Method::GET, JERRY).await, none);
}

/// Nobody's tablet, on a conversation begun there: it may read it, and has no member to vote as.
#[tokio::test]
async fn a_device_linked_to_nobody_is_told_so() {
    let home = household().await;
    open_answer(&home).await;
    let devices = home.state.device_registry.list_devices().await.unwrap();
    let tablet = devices.iter().find(|d| d.name == "Kitchen tablet").unwrap();
    home.state
        .session_storage
        .mark_surface(
            "open",
            pond_core::user_data::domain::session::SessionSurface::Phone,
            Some(&tablet.id),
        )
        .await
        .unwrap();

    assert_eq!(shown(&home, TABLET).await, Value::Null);
    let refusals = [
        vote(&home, TABLET, json!(true)).await,
        home.send(Method::GET, MINE, TABLET, None).await,
        home.send(Method::DELETE, MINE, TABLET, None).await,
    ];
    for (status, body) in refusals {
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["reason"], "not_linked", "{body}");
        assert!(body["error"].is_string(), "{body}");
    }
}

/// A guest may not read nobody's conversations, so may not vote in one either.
#[tokio::test]
async fn a_vote_needs_the_conversation() {
    let home = household().await;
    open_answer(&home).await;
    let (status, body) = vote(&home, ADA, json!(true)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let missing = "/api/v1/sessions/open/messages/nope/feedback";
    let liked = Some(json!({"liked": true}));
    let (status, body) = home.send(Method::PUT, missing, LIZ, liked).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_turn_names_its_answer_and_keeps_its_outcomes_once() {
    let home = home_of(&Arc::default()).await;
    let (status, stream) = ask(&home).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    let answer = done(&stream)["assistant_message_id"]
        .as_str()
        .expect("the saved answer's id")
        .to_string();
    let rows = home.state.session_storage.get_messages("beans").await;
    assert_eq!(rows.unwrap().last().unwrap().id, answer);

    let kept = [
        (
            answer.clone(),
            "giap-weather__get_current_weather".to_string(),
            true,
        ),
        (answer, "giap-device__set_device".to_string(), false),
    ];
    assert_eq!(outcomes(&home).await, kept);

    let (status, body) = ask(&home).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(outcomes(&home).await, kept, "a repeat keeps nothing twice");

    let counts = json!({"votes": 0, "tool_outcomes": 2});
    assert_eq!(mine(&home, Method::GET, LIZ).await, counts);
    home.state.profile_repo.delete(&home.liz).await.unwrap();
    assert!(outcomes(&home).await.is_empty(), "they go with her");
}

#[tokio::test]
async fn a_stopped_turn_keeps_no_outcomes() {
    let script = Arc::new(OneOfTwoFails {
        holds: true,
        ..Default::default()
    });
    let home = home_of(&script).await;
    let stopping = async {
        let said = async {
            while !script.said_it_all.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), said)
            .await
            .expect("the engine is asked");
        let (status, body) = home
            .send(Method::DELETE, "/api/v1/chat/sends/m-1", LIZ, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    let ((status, stream), ()) = tokio::join!(ask(&home), stopping);
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert_eq!(done(&stream)["interrupted"], true, "{stream}");
    let rows = home.state.session_storage.get_messages("beans").await;
    assert!(rows.unwrap().len() > 1, "what it had said is kept");
    assert!(outcomes(&home).await.is_empty());
}

/// Each route is asked with an engine that finishes too, or an empty table would prove nothing.
#[tokio::test]
async fn a_turn_whose_engine_gave_up_keeps_no_outcomes() {
    for route in ["/api/v1/chat/stream", "/api/v1/agent/chat/stream"] {
        for (gives_up, kept) in [(false, 2), (true, 0)] {
            let home = home_of(&Arc::new(OneOfTwoFails {
                gives_up,
                ..Default::default()
            }))
            .await;
            let body = json!({"session_id": "beans", "message": "is it dry?"});
            let (status, stream) = home.send(Method::POST, route, LIZ, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{route}: {stream}");
            let said = stream.as_str().expect("an event stream");
            assert_eq!(said.contains("the model went away"), gives_up, "{route}");
            let rows = home.state.session_storage.get_messages("beans").await;
            assert!(rows.unwrap().len() > 1, "{route}: what was said is kept");
            assert_eq!(outcomes(&home).await.len(), kept, "{route}: {gives_up}");
        }
    }
}
