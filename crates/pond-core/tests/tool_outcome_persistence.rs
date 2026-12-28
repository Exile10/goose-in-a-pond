//! Whether each tool call behind an answer worked is kept under that answer, for a typed turn and
//! a spoken one alike, and losing it never costs the answer.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use pond_core::models::domain::message::Role;
use pond_core::models::ports::agent::Agent;
use pond_core::shared::domain::agent::{AgentRequest, AgentResponse, AgentStreamEvent};
use pond_core::shared::services::chat::ChatService;
use pond_core::user_data::domain::answer_feedback::ToolOutcome;
use pond_core::user_data::domain::session::{Session, SessionMessage};
use pond_core::user_data::ports::session_storage::{SessionStorage, SessionStorageError};

#[derive(Default)]
struct RecordingStorage {
    msgs: Mutex<Vec<SessionMessage>>,
    /// (message id, outcome)
    outcomes: Mutex<Vec<(String, ToolOutcome)>>,
    refuses_outcomes: bool,
}

impl RecordingStorage {
    fn answers(&self) -> Vec<SessionMessage> {
        let msgs = self.msgs.lock().unwrap();
        msgs.iter()
            .filter(|m| m.message.role == Role::Assistant)
            .cloned()
            .collect()
    }

    /// Tool name and whether it worked, for each outcome kept under `message_id`.
    fn kept_under(&self, message_id: &str) -> Vec<(String, bool)> {
        let outcomes = self.outcomes.lock().unwrap();
        outcomes
            .iter()
            .filter(|(id, _)| id == message_id)
            .map(|(_, o)| (o.tool.clone(), o.worked))
            .collect()
    }
}

#[async_trait]
impl SessionStorage for RecordingStorage {
    async fn create_session(&self, session_id: String) -> Result<Session, SessionStorageError> {
        Ok(Session::new(session_id))
    }
    async fn get_session(&self, session_id: &str) -> Result<Session, SessionStorageError> {
        Ok(Session::new(session_id.to_string()))
    }
    async fn add_message(
        &self,
        _session_id: String,
        message: SessionMessage,
    ) -> Result<SessionMessage, SessionStorageError> {
        self.msgs.lock().unwrap().push(message.clone());
        Ok(message)
    }
    async fn get_messages(
        &self,
        _session_id: &str,
    ) -> Result<Vec<SessionMessage>, SessionStorageError> {
        Ok(self.msgs.lock().unwrap().clone())
    }
    async fn update_title(
        &self,
        _session_id: &str,
        _title: String,
    ) -> Result<(), SessionStorageError> {
        Ok(())
    }
    async fn delete_session(&self, _session_id: &str) -> Result<(), SessionStorageError> {
        Ok(())
    }
    async fn list_sessions(&self) -> Result<Vec<Session>, SessionStorageError> {
        Ok(Vec::new())
    }
    async fn get_messages_paginated(
        &self,
        session_id: &str,
        _limit: usize,
        _offset: usize,
    ) -> Result<Vec<SessionMessage>, SessionStorageError> {
        self.get_messages(session_id).await
    }
    async fn get_recent_messages(
        &self,
        session_id: &str,
        _limit: usize,
    ) -> Result<Vec<SessionMessage>, SessionStorageError> {
        self.get_messages(session_id).await
    }
    async fn add_tool_outcomes(
        &self,
        _session_id: &str,
        message_id: &str,
        outcomes: &[ToolOutcome],
    ) -> Result<u64, SessionStorageError> {
        if self.refuses_outcomes {
            return Err(SessionStorageError::StorageError("disk full".to_string()));
        }
        let mut kept = self.outcomes.lock().unwrap();
        kept.extend(outcomes.iter().map(|o| (message_id.to_string(), o.clone())));
        Ok(outcomes.len() as u64)
    }
}

/// Reads the weather, fails to switch a lamp, and answers.
struct OneOfTwoFails;

#[async_trait]
impl Agent for OneOfTwoFails {
    async fn chat(&self, _request: AgentRequest) -> Result<AgentResponse> {
        unimplemented!("these turns stream")
    }
    async fn chat_stream(
        &self,
        request: AgentRequest,
    ) -> Result<BoxStream<'static, Result<AgentStreamEvent>>> {
        let result = |id: &str, tool: &str, failed: bool| {
            Ok(AgentStreamEvent::ToolResult {
                id: id.to_string(),
                tool: tool.to_string(),
                content: "words".to_string(),
                card: None,
                keep: None,
                outcome: None,
                failed,
            })
        };
        let events = vec![
            result("c1", "giap-weather__get_current_weather", false),
            result("c2", "giap-device__set_device", true),
            Ok(AgentStreamEvent::Text {
                content: "It is dry, but the lamp did not answer.".to_string(),
            }),
            Ok(AgentStreamEvent::Done {
                session_id: request.session_id,
                model_role: request.model_role,
                usage: None,
                stats: None,
            }),
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

fn service(storage: &Arc<RecordingStorage>) -> ChatService {
    ChatService::new(
        Arc::new(OneOfTwoFails),
        "outcomes".to_string(),
        storage.clone(),
    )
}

fn one_good_one_bad() -> Vec<ToolOutcome> {
    vec![
        ToolOutcome::of("c1", "giap-weather__get_current_weather", false, None),
        ToolOutcome::of("c2", "giap-device__set_device", true, None),
    ]
}

fn expected() -> Vec<(String, bool)> {
    vec![
        ("giap-weather__get_current_weather".to_string(), true),
        ("giap-device__set_device".to_string(), false),
    ]
}

#[tokio::test]
async fn a_typed_turns_outcomes_are_kept_under_the_answer_it_returns_and_not_the_next() {
    let storage = Arc::new(RecordingStorage::default());
    let service = service(&storage);

    service.note_tool_outcomes(one_good_one_bad());
    let first = service
        .persist_assistant_turn(Vec::new(), "It is dry.", None, None)
        .await
        .unwrap();
    let second = service
        .persist_assistant_turn(Vec::new(), "You are welcome.", None, None)
        .await
        .unwrap();

    let answers = storage.answers();
    assert_eq!(answers[0].id, first, "the id returned is the answer's");
    assert_eq!(answers[1].id, second);
    assert_eq!(storage.kept_under(&first), expected());
    assert!(storage.kept_under(&second).is_empty(), "one turn, once");
}

/// The engine reports a call it could not read as a failed one with no name: no tool ran.
#[tokio::test]
async fn a_call_that_names_no_tool_is_not_kept() {
    let storage = Arc::new(RecordingStorage::default());
    let service = service(&storage);

    let mut outcomes = one_good_one_bad();
    outcomes.push(ToolOutcome::of("c3", "", true, None));
    service.note_tool_outcomes(outcomes);
    let id = service
        .persist_assistant_turn(Vec::new(), "It is dry.", None, None)
        .await
        .unwrap();
    assert_eq!(storage.kept_under(&id), expected());
}

/// A spoken answer keeps no record of its calls, so this is the only trace of them.
#[tokio::test]
async fn a_spoken_turns_outcomes_are_kept_and_its_row_still_names_no_calls() {
    let storage = Arc::new(RecordingStorage::default());
    service(&storage)
        .chat_stream_once("switch the lamp on".to_string())
        .await
        .unwrap();

    let answers = storage.answers();
    assert_eq!(answers.len(), 1);
    assert!(answers[0].message.tool_calls.is_empty());
    assert_eq!(storage.kept_under(&answers[0].id), expected());
}

#[tokio::test]
async fn outcomes_that_cannot_be_kept_do_not_cost_the_answer() {
    let storage = Arc::new(RecordingStorage {
        refuses_outcomes: true,
        ..Default::default()
    });
    let service = service(&storage);

    service.note_tool_outcomes(one_good_one_bad());
    let id = service
        .persist_assistant_turn(Vec::new(), "It is dry.", None, None)
        .await
        .expect("the answer is saved all the same");
    assert_eq!(storage.answers()[0].id, id);
}
