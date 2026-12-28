//! One turn per message a phone sends under its own id: the id is recorded with the message, and
//! one that has a record never starts a turn again. The phone asks here what became of it, and
//! stops it here before it knows the run. Ids are logged, never words.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::{
    extract::{Path, State},
    http::{header::RETRY_AFTER, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pond_core::user_data::domain::session::ChatSend;
use pond_core::user_data::ports::session_storage::SessionStorageError;
use serde::Serialize;
use serde_json::{json, Value};

use crate::member_access::Caller;
use crate::routes::{cancel_handle, may_reattach, proven_device};
use crate::runs::RunHandle;
use crate::AppState;

type Refusal = (StatusCode, Json<Value>);

/// Seconds a phone waits before it asks again about a message still being checked.
const LOOK_AGAIN_SECS: &str = "2";

/// The messages being checked now, by device and id, and whether each was stopped meanwhile: taken
/// up, and not yet past the last point where the pond may refuse them.
#[derive(Clone, Default)]
pub(crate) struct SendsInFlight(Arc<Mutex<HashMap<(String, String), bool>>>);

impl SendsInFlight {
    /// `None` while another request holds the same id.
    pub(crate) fn hold(&self, device_id: &str, client_message_id: &str) -> Option<HeldSend> {
        let key = (device_id.to_owned(), client_message_id.to_owned());
        let mut held = self.lock();
        if held.contains_key(&key) {
            return None;
        }
        held.insert(key.clone(), false);
        drop(held);
        Some(HeldSend {
            sends: self.clone(),
            key,
        })
    }

    fn holds(&self, device_id: &str, client_message_id: &str) -> bool {
        self.lock()
            .contains_key(&(device_id.to_owned(), client_message_id.to_owned()))
    }

    /// Marks a held message as stopped; `false` when nobody holds it.
    fn stop(&self, device_id: &str, client_message_id: &str) -> bool {
        let key = (device_id.to_owned(), client_message_id.to_owned());
        match self.lock().get_mut(&key) {
            Some(stopped) => {
                *stopped = true;
                true
            }
            None => false,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<(String, String), bool>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A message being checked, until it drops: a refusal or a panic gives the id back too.
pub(crate) struct HeldSend {
    sends: SendsInFlight,
    key: (String, String),
}

impl HeldSend {
    /// The record this message leaves in `session_id`, before what became of it is filled in.
    pub(crate) fn record(&self, session_id: &str) -> ChatSend {
        ChatSend {
            session_id: Some(session_id.to_owned()),
            ..bare(&self.key.0, &self.key.1)
        }
    }

    /// The record this message leaves when `run` is its turn.
    pub(crate) fn turn_record(&self, run: &RunHandle) -> ChatSend {
        ChatSend {
            run_id: Some(run.run_id.clone()),
            ..self.record(&run.session_id)
        }
    }

    fn stopped(&self) -> bool {
        self.sends.lock().get(&self.key).copied().unwrap_or(false)
    }
}

impl Drop for HeldSend {
    fn drop(&mut self) {
        self.sends.lock().remove(&self.key);
    }
}

fn bare(device_id: &str, client_message_id: &str) -> ChatSend {
    ChatSend {
        device_id: device_id.to_owned(),
        client_message_id: client_message_id.to_owned(),
        session_id: None,
        message_id: None,
        run_id: None,
        batch_id: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SendState {
    /// Taken up, and still the pond's to refuse.
    Starting,
    Running,
    /// Something follows it in the conversation, which says what.
    Answered,
    Unanswered,
    /// It answered the questions a turn was waiting on, and started none of its own.
    QuestionAnswered,
    /// Stopped before it was saved, or no longer in its conversation.
    Removed,
}

/// What became of one message. Every key is always present.
#[derive(Debug, Serialize)]
pub(crate) struct SendJson {
    client_message_id: String,
    state: SendState,
    session_id: Option<String>,
    user_message_id: Option<String>,
    run_id: Option<String>,
    epoch: Option<String>,
    batch_id: Option<String>,
}

impl SendJson {
    fn starting(client_message_id: &str) -> Self {
        Self {
            client_message_id: client_message_id.to_owned(),
            state: SendState::Starting,
            session_id: None,
            user_message_id: None,
            run_id: None,
            epoch: None,
            batch_id: None,
        }
    }

    /// The answer to a repeat: a 409, never a stream.
    pub(crate) fn already_sent(self) -> Response {
        tracing::info!(
            target: "giap::trace",
            kind = "chat_send_repeated",
            client_message_id = %self.client_message_id,
            state = ?self.state,
            "a message was sent again; no second turn was started"
        );
        let mut body = json!(self);
        body["error"] = json!("This message was already sent");
        body["code"] = json!("already_sent");
        let mut response = (StatusCode::CONFLICT, Json(body)).into_response();
        if self.state == SendState::Starting {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static(LOOK_AGAIN_SECS));
        }
        response
    }
}

/// What a message's id says about it when it arrives.
pub(crate) enum TakenUp {
    First(HeldSend),
    Repeat(SendJson),
}

/// Holds a message's id for its turn, or says what became of the one it repeats. Runs before the
/// conversation is looked at, so a repeat never brings a deleted one back.
pub(crate) async fn take_up(
    state: &Arc<AppState>,
    caller: &Caller,
    client_message_id: &str,
    resumable: bool,
) -> Result<TakenUp, Refusal> {
    let device_id = sender(caller, client_message_id)?;
    if !resumable {
        return Err(refused(
            "client_message_id_needs_resumable",
            "A message sent under its own id needs `resumable: true`",
        ));
    }
    let Some(held) = state.runs.sends.hold(&device_id, client_message_id) else {
        return Ok(TakenUp::Repeat(SendJson::starting(client_message_id)));
    };
    match settled(state, &held).await? {
        Some(send) => Ok(TakenUp::Repeat(standing(state, caller, send).await?)),
        None => Ok(TakenUp::First(held)),
    }
}

/// The record of a message the caller holds. One naming questions nobody answered was cut off by a
/// crash before the words reached them: it is given back, so the words can still be sent.
async fn settled(state: &AppState, held: &HeldSend) -> Result<Option<ChatSend>, Refusal> {
    let (device_id, client_message_id) = &held.key;
    let Some(send) = recorded(state, device_id, client_message_id).await? else {
        return Ok(None);
    };
    let Some(batch_id) = &send.batch_id else {
        return Ok(Some(send));
    };
    let unanswered = state
        .engine
        .desk
        .repo()
        .batch_unanswered(batch_id)
        .await
        .map_err(|e| unavailable(SessionStorageError::General(format!("{e:#}"))))?;
    if !unanswered {
        return Ok(Some(send));
    }
    state
        .session_storage
        .forget_send(device_id, client_message_id)
        .await
        .map_err(unavailable)?;
    tracing::info!(
        target: "giap::trace",
        kind = "chat_send_answer_lost",
        client_message_id = %client_message_id,
        batch_id = %batch_id,
        "a message was recorded as an answer that was never kept; its id is given back"
    );
    Ok(None)
}

/// What the pond holds about a message nobody has in hand.
enum Known {
    /// Somebody has, after all.
    Held,
    Nothing,
    Kept(ChatSend),
}

/// The hold is read before the record: the other way round, one being saved in between would look
/// unknown.
async fn known(
    state: &AppState,
    device_id: &str,
    client_message_id: &str,
) -> Result<Known, Refusal> {
    let sends = &state.runs.sends;
    if sends.holds(device_id, client_message_id) {
        return Ok(Known::Held);
    }
    let found = match recorded(state, device_id, client_message_id).await? {
        // Held while it is settled, so it is never given back under words being sent again.
        Some(send) if send.batch_id.is_some() => match sends.hold(device_id, client_message_id) {
            Some(held) => settled(state, &held).await?,
            None => return Ok(Known::Held),
        },
        found => found,
    };
    Ok(found.map_or(Known::Nothing, Known::Kept))
}

/// What became of this device's message, or `None` when the pond never took it.
async fn send_state(
    state: &Arc<AppState>,
    caller: &Caller,
    device_id: &str,
    client_message_id: &str,
) -> Result<Option<SendJson>, Refusal> {
    match known(state, device_id, client_message_id).await? {
        Known::Held => Ok(Some(SendJson::starting(client_message_id))),
        Known::Nothing => Ok(None),
        Known::Kept(send) => Ok(Some(standing(state, caller, send).await?)),
    }
}

/// The answer to a message whose id a stop took while it was being checked.
pub(crate) async fn repeat_of(
    state: &Arc<AppState>,
    caller: &Caller,
    send: &ChatSend,
) -> Result<Response, Refusal> {
    let now = match recorded(state, &send.device_id, &send.client_message_id).await? {
        Some(kept) => standing(state, caller, kept).await?,
        None => SendJson::starting(&send.client_message_id),
    };
    Ok(now.already_sent())
}

/// Gives the id back when the questions closed before its words reached them: `None`, and the words
/// go on as a turn. One stopped while they were tried is recorded as stopped instead, and answered.
pub(crate) async fn give_back(
    state: &Arc<AppState>,
    caller: &Caller,
    held: &HeldSend,
    send: &ChatSend,
) -> Result<Option<Response>, Refusal> {
    let storage = &state.session_storage;
    storage
        .forget_send(&send.device_id, &send.client_message_id)
        .await
        .map_err(unavailable)?;
    // Only after that: `stop` marks the hold before it reads the record, so one that found it is
    // seen here, and one that did not records the stop itself.
    if held.stopped() {
        storage
            .claim_send(&bare(&send.device_id, &send.client_message_id))
            .await
            .map_err(unavailable)?;
        tracing::info!(
            target: "giap::trace",
            kind = "chat_send_stopped",
            client_message_id = %send.client_message_id,
            "a message was stopped while its words were tried as an answer"
        );
        return repeat_of(state, caller, send).await.map(Some);
    }
    tracing::info!(
        target: "giap::trace",
        kind = "chat_send_batch_closed",
        client_message_id = %send.client_message_id,
        "the questions closed before the words reached them; they go on as a turn"
    );
    Ok(None)
}

/// Marks the record of a turn that ended, however it did. Without the mark the next start would
/// take the turn for one a stop cut off.
pub(crate) async fn turn_ended(state: &AppState, send: &ChatSend) {
    match state.session_storage.end_send(send).await {
        Ok(()) => tracing::info!(
            target: "giap::trace",
            kind = "chat_send_ended",
            client_message_id = %send.client_message_id,
            "a message's turn ended"
        ),
        Err(error) => tracing::warn!(
            %error,
            client_message_id = %send.client_message_id,
            "could not mark a message's turn as ended; a restart may call it interrupted"
        ),
    }
}

/// What a recorded message has come to.
async fn standing(
    state: &Arc<AppState>,
    caller: &Caller,
    send: ChatSend,
) -> Result<SendJson, Refusal> {
    let run = match held_run(state, &send) {
        Some(run) if may_reattach(state, &run, caller).await? => Some(run),
        _ => None,
    };
    let running = run.as_ref().is_some_and(|run| !run.state().is_terminal());
    let now = if send.batch_id.is_some() {
        SendState::QuestionAnswered
    } else if running {
        SendState::Running
    } else {
        let after = match (&send.session_id, &send.message_id) {
            (Some(session), Some(message)) => state
                .session_storage
                .messages_after(session, message)
                .await
                .map_err(unavailable)?,
            _ => None,
        };
        match after {
            None => SendState::Removed,
            Some(0) => SendState::Unanswered,
            Some(_) => SendState::Answered,
        }
    };
    let run = run.filter(|_| now != SendState::Removed);
    Ok(SendJson {
        client_message_id: send.client_message_id,
        state: now,
        session_id: send.session_id,
        user_message_id: send.message_id,
        epoch: run.as_ref().map(|_| state.runs.epoch.clone()),
        run_id: run.map(|run| run.run_id.clone()),
        batch_id: send.batch_id,
    })
}

/// `GET /chat/sends/{client_message_id}`: what became of a message this device sent.
pub(crate) async fn look(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(client_message_id): Path<String>,
) -> Result<Json<SendJson>, Refusal> {
    let device_id = sender(&caller, &client_message_id)?;
    send_state(&state, &caller, &device_id, &client_message_id)
        .await?
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "The pond has not taken this message",
                    "code": "unknown_send",
                })),
            )
        })
}

/// `DELETE /chat/sends/{client_message_id}`: stops the message wherever it has got to. One the pond
/// has not saved leaves a record in its place, so that arriving later it finds its id taken.
pub(crate) async fn stop(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(client_message_id): Path<String>,
) -> Result<Json<SendJson>, Refusal> {
    let device_id = sender(&caller, &client_message_id)?;
    let send = loop {
        let stopped = bare(&device_id, &client_message_id);
        if state
            .session_storage
            .claim_send(&stopped)
            .await
            .map_err(unavailable)?
        {
            tracing::info!(
                target: "giap::trace",
                kind = "chat_send_stopped",
                client_message_id = %client_message_id,
                "a message was stopped before it was saved"
            );
            return Ok(Json(standing(&state, &caller, stopped).await?));
        }
        // Marked before the record is read: words being tried as an answer look for the mark once
        // they have given their id back.
        let held = state.runs.sends.stop(&device_id, &client_message_id);
        let found = if held {
            recorded(&state, &device_id, &client_message_id).await?
        } else {
            match known(&state, &device_id, &client_message_id).await? {
                Known::Kept(send) => Some(send),
                Known::Held | Known::Nothing => None,
            }
        };
        // None only when the id was given back or taken up in between: claim it again.
        if let Some(send) = found {
            break send;
        }
    };
    if let Some(run) = held_run(&state, &send) {
        if may_reattach(&state, &run, &caller).await? {
            cancel_handle(&run, caller.device());
        }
    }
    match send_state(&state, &caller, &device_id, &client_message_id).await? {
        Some(now) => Ok(Json(now)),
        // Given back since: its message went with it, which is what was asked.
        None => Ok(Json(standing(&state, &caller, send).await?)),
    }
}

fn held_run(state: &AppState, send: &ChatSend) -> Option<Arc<RunHandle>> {
    state.runs.registry.get(send.run_id.as_deref()?)
}

async fn recorded(
    state: &AppState,
    device_id: &str,
    client_message_id: &str,
) -> Result<Option<ChatSend>, Refusal> {
    state
        .session_storage
        .find_send(device_id, client_message_id)
        .await
        .map_err(unavailable)
}

/// The device a well-formed id belongs to: the one the token proves, never one the caller names.
fn sender(caller: &Caller, client_message_id: &str) -> Result<String, Refusal> {
    if !crate::idempotency::valid_key(client_message_id) {
        return Err(refused(
            "invalid_client_message_id",
            "`client_message_id` must be 1 to 255 visible ASCII characters",
        ));
    }
    proven_device(caller.principal())
        .id()
        .map(str::to_owned)
        .ok_or_else(|| {
            refused(
                "client_message_id_needs_device",
                "Only a paired device can send a message under its own id",
            )
        })
}

/// The answer to an id on a route that does not keep them, rather than dropping it unsaid.
pub(crate) fn unsupported() -> Refusal {
    refused(
        "client_message_id_unsupported",
        "`client_message_id` is only for /api/v1/chat/stream",
    )
}

fn refused(code: &'static str, words: &str) -> Refusal {
    tracing::info!(
        target: "giap::trace",
        kind = "chat_send_refused",
        code,
        "a message id was refused"
    );
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": words, "code": code})),
    )
}

/// The pond could not read or keep the record. Asked again it may well answer.
pub(crate) fn unavailable(error: SessionStorageError) -> Refusal {
    tracing::warn!(%error, "could not read or keep the record of a message id");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "the pond could not look this message up; try again"})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::FromRequestParts;
    use pond_core::security::ports::policy::Principal;

    #[test]
    fn an_id_is_held_once_per_device_until_its_turn_lets_go() {
        let sends = SendsInFlight::default();
        let held = sends.hold("phone", "m").expect("nobody holds it");
        assert!(sends.hold("phone", "m").is_none());
        assert!(sends.hold("tablet", "m").is_some());
        assert!(sends.holds("phone", "m"));

        assert!(!held.stopped());
        assert!(sends.stop("phone", "m"));
        assert!(held.stopped());

        drop(held);
        assert!(!sends.holds("phone", "m"));
        assert!(!sends.stop("phone", "m"), "nobody holds it to be stopped");
        assert!(!sends.hold("phone", "m").expect("let go").stopped());
    }

    /// The stop finds the record of an answer, so it leaves none of its own to block the turn.
    #[tokio::test]
    async fn a_message_stopped_while_it_is_tried_as_an_answer_does_not_run() {
        let built = crate::test_support::app_state().await;
        let state = Arc::new(built.state);
        let phone = Principal::token("phone").with_device("phone");
        let (mut parts, ()) = axum::http::Request::new(()).into_parts();
        parts.extensions.insert(phone);
        let caller = Caller::from_request_parts(&mut parts, &()).await.unwrap();

        for stopped in [true, false] {
            let held = state
                .runs
                .sends
                .hold("phone", "m")
                .expect("nobody holds it");
            let send = ChatSend {
                batch_id: Some("batch".into()),
                ..held.record("trip")
            };
            assert!(state.session_storage.claim_send(&send).await.unwrap());
            if stopped {
                let id = Path("m".to_string());
                let now = stop(State(state.clone()), caller.clone(), id).await;
                assert_eq!(now.unwrap().0.state, SendState::Starting);
            }

            let answer = give_back(&state, &caller, &held, &send).await.unwrap();
            assert_eq!(
                answer.map(|a| a.status()),
                stopped.then_some(StatusCode::CONFLICT)
            );
            drop(held);
            let left = send_state(&state, &caller, "phone", "m").await.unwrap();
            assert_eq!(
                left.map(|now| now.state),
                stopped.then_some(SendState::Removed)
            );
            state
                .session_storage
                .forget_send("phone", "m")
                .await
                .unwrap();
        }
    }

    #[test]
    fn only_a_message_still_being_checked_says_when_to_ask_again() {
        let starting = SendJson::starting("m").already_sent();
        assert_eq!(starting.status(), StatusCode::CONFLICT);
        assert_eq!(starting.headers()[RETRY_AFTER], LOOK_AGAIN_SECS);

        let gone = SendJson {
            state: SendState::Removed,
            ..SendJson::starting("m")
        };
        assert!(gone.already_sent().headers().get(RETRY_AFTER).is_none());
    }
}
