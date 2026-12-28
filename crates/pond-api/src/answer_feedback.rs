//! What a member thought of Goose's answers, counted and erased by that member alone. Collected
//! only: nothing trains on it. The vote itself is cast on the message, in `routes.rs`.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use pond_core::user_data::domain::answer_feedback::FeedbackCounts;
use serde_json::json;

use crate::me::{server_error, Failure};
use crate::member_access::{member_of, Caller};
use crate::AppState;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/me/feedback", get(counts).delete(erase))
}

/// There is no member to keep a vote for, or to look one up by.
pub(crate) fn not_linked(caller: &Caller) -> Failure {
    tracing::info!(
        target: "giap::trace",
        kind = "answer_feedback_refused",
        device = caller.device().unwrap_or("none"),
        "feedback on answers is a member's own, and this caller is linked to nobody"
    );
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "who_are_you: this device is not linked to a member yet",
            "reason": "not_linked",
        })),
    )
}

async fn counts(
    State(state): State<Arc<AppState>>,
    caller: Caller,
) -> Result<Json<FeedbackCounts>, Failure> {
    let Some(member) = member_of(&state, &caller).await else {
        return Err(not_linked(&caller));
    };
    match state.session_storage.feedback_counts(&member).await {
        Ok(counts) => Ok(Json(counts)),
        Err(e) => {
            tracing::warn!(error = %e, profile_id = %member, "could not count a member's feedback");
            Err(server_error(e))
        }
    }
}

/// Answers with what was erased. The conversations themselves stay.
async fn erase(
    State(state): State<Arc<AppState>>,
    caller: Caller,
) -> Result<Json<FeedbackCounts>, Failure> {
    let Some(member) = member_of(&state, &caller).await else {
        return Err(not_linked(&caller));
    };
    match state.session_storage.forget_feedback(&member).await {
        Ok(erased) => {
            tracing::info!(
                target: "giap::trace",
                kind = "answer_feedback_erased",
                votes = erased.votes,
                tool_outcomes = erased.tool_outcomes,
                "a member erased their feedback on answers"
            );
            Ok(Json(erased))
        }
        Err(e) => {
            tracing::warn!(error = %e, profile_id = %member, "could not erase a member's feedback");
            Err(server_error(e))
        }
    }
}
