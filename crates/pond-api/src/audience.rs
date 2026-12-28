//! Who each route is for. Three audiences are enforced here, in front of the handlers; the test lists
//! in `audience/tests.rs` name everyone else's, and fail for a route that is in none of them.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, HttpBody};
use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::services::household_permission::{
    may_change_household, may_read_logs, may_see_household, PermissionDecision,
};

use crate::member_access::{caller_role, lives_here, Caller};
use crate::routes::permission_denied;
use crate::AppState;

/// The owner alone: the logs hold every member's day, and the debug switch decides what they show.
const OWNER: &[&str] = &[
    "PUT /developer/debug",
    "GET /logs",
    "GET /logs/export",
    "GET /logs/stream",
];

/// Any member but a guest: what changes the household's setup, spends its disk or bandwidth, or
/// shows its keys.
const HOUSEHOLD: &[&str] = &[
    "DELETE /activity",
    "POST /agent/extras",
    "DELETE /agent/extras/{key}",
    "POST /agents/prefills/rebuild",
    "POST /agents/suggestions/{template}/enable",
    "DELETE /agents/voice",
    "PUT /agents/voice",
    "POST /agents/{name}/prefill/rebuild",
    "DELETE /browser",
    "POST /browser/install",
    "POST /context/index/rebuild",
    "POST /context/sync",
    "POST /devices",
    "POST /devices/commission",
    "POST /extensions",
    "DELETE /extensions/{name}",
    "PATCH /extensions/{name}",
    "GET /extensions/{name}/secrets",
    "POST /extensions/{name}/secrets",
    "GET /faces/debug/eval",
    "GET /faces/debug/pairwise",
    "POST /lane/jobs/{job}/run",
    "POST /marketplace/{id}/install",
    "POST /memory/consolidate",
    "POST /memory/consolidate/stop",
    "POST /mesh/peers",
    "DELETE /mesh/peers/{peer_id}",
    "POST /mesh/peers/{peer_id}/credit",
    "POST /models/cleanup",
    "POST /models/download/control",
    "POST /models/download/url",
    "POST /models/ollama/pull",
    "POST /models/registry/refresh",
    "POST /models/rollback",
    "POST /models/scan",
    "DELETE /models/{category}/{name}",
    "POST /models/{category}/{name}/companions/pictures",
    "POST /models/{category}/{name}/download",
    "POST /models/{category}/{name}/revoke",
    "POST /oauth/authorize",
    "DELETE /prompts/{name}",
    "PUT /prompts/{name}",
    "POST /prompts/{name}/reset",
    "POST /recipes",
    "DELETE /recipes/{id}",
    "PUT /recipes/{id}",
    "POST /rooms",
    "DELETE /rooms/{id}",
    "PUT /rooms/{id}",
    "POST /rules",
    "POST /schedules",
    "GET /secrets",
    "DELETE /secrets/{key}",
    "PUT /secrets/{key}",
    "GET /secrets/{key}/exists",
    "GET /security/policy-report",
    "POST /sessions/retitle",
    "POST /skills",
    "DELETE /skills/{id}",
    "PUT /skills/{id}",
    "PUT /vision/config",
    "POST /voice/prints/model",
    "PUT /voice/room",
    "DELETE /web-search/key",
    "PUT /web-search/key",
];

/// Those who live here ([`lives_here`]): what shows the home and who is in it, whose devices it
/// knows, what it hears and speaks through, and its own sign-in to its music service. A guest is not
/// one, nor is a phone linked to nobody in a home of several.
const MEMBERS: &[&str] = &[
    "GET /activity",
    "GET /activity/summary",
    "GET /audio/devices",
    "POST /audio/devices/test",
    "GET /camera/events",
    "PATCH /camera/events/{id}/acknowledge",
    "GET /camera/events/{id}/snapshot",
    "GET /camera/snapshot",
    "GET /camera/stream",
    "GET /camera/{camera_id}/snapshot",
    "GET /camera/{camera_id}/stream",
    "GET /cameras",
    "GET /connections/bluetooth/devices",
    "GET /faces",
    "GET /player/user-token",
    "GET /schedules/events",
    "GET /sensors/{device_id}",
    "GET /vision/config",
    "GET /vision/events/stream",
    "GET /vision/status",
];

/// How often the caller of an open stream is looked at again, so that one made a guest, unlinked or
/// signed out stops being sent it without closing the app.
const STREAM_RECHECK: Duration = Duration::from_secs(5);

/// What decides whether a caller is in a route's audience.
enum Audience {
    Role(fn(Option<Role>) -> PermissionDecision),
    Members,
}

/// This route's audience, or `None` when its handler decides.
fn enforced(route: &str) -> Option<Audience> {
    if OWNER.contains(&route) {
        Some(Audience::Role(may_read_logs))
    } else if HOUSEHOLD.contains(&route) {
        Some(Audience::Role(may_change_household))
    } else if MEMBERS.contains(&route) {
        Some(Audience::Members)
    } else {
        None
    }
}

/// `GET /logs` for a matched path, as the lists above spell it. Axum answers `HEAD` with the `GET`
/// handler, so it is the same route.
fn route_name(method: &Method, matched: &str) -> String {
    let method = if method == Method::HEAD {
        &Method::GET
    } else {
        method
    };
    format!(
        "{method} {}",
        matched.strip_prefix("/api/v1").unwrap_or(matched)
    )
}

/// Refuses a caller this route is not for with a 403 naming the owner. Runs after authentication.
pub(crate) async fn enforce(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let route = parts
        .extensions
        .get::<MatchedPath>()
        .map(|path| route_name(&parts.method, path.as_str()));
    if let Some((route, audience)) = route.and_then(|r| enforced(&r).map(|who| (r, who))) {
        let Ok(caller) = Caller::from_request_parts(&mut parts, &state).await;
        let decision = match audience {
            Audience::Role(decide) => decide(caller_role(&state, &caller).await),
            Audience::Members => match lives_here(&state, &caller).await {
                Ok(here) => may_see_household(here),
                Err(cannot_tell) => return cannot_tell.into_response(),
            },
        };
        if let PermissionDecision::Denied {
            reason,
            grantable_by,
        } = decision
        {
            tracing::warn!(
                target: "giap::trace",
                kind = "route_refused",
                route,
                device = caller.device().unwrap_or("none"),
                reason,
                "a caller asked for a route that is not for them"
            );
            return permission_denied(&state, reason, grantable_by)
                .await
                .into_response();
        }
        if matches!(audience, Audience::Members) {
            let answer = next.run(Request::from_parts(parts, body)).await;
            return while_they_live_here(state, caller, route, answer);
        }
    }
    next.run(Request::from_parts(parts, body)).await
}

/// `answer`, ended early if it is a stream and its caller stops being one of the household.
pub(crate) fn while_they_live_here(
    state: Arc<AppState>,
    caller: Caller,
    route: String,
    answer: Response,
) -> Response {
    let caller = Arc::new((caller, route));
    ended_when_not(answer, STREAM_RECHECK, move || {
        let (state, caller) = (state.clone(), caller.clone());
        async move {
            let (caller, route) = &*caller;
            let here = matches!(lives_here(&state, caller).await, Ok(true));
            if !here {
                tracing::warn!(
                    target: "giap::trace",
                    kind = "stream_ended_for_visitor",
                    route,
                    device = caller.device().unwrap_or("none"),
                    "an open stream was ended: its caller is not known to live here now"
                );
            }
            here
        }
    })
}

/// `answer`, ended early if it is a stream and `device` stops being signed in: its token was checked
/// only when the request came.
pub(crate) fn while_signed_in(state: Arc<AppState>, device: String, answer: Response) -> Response {
    if device.is_empty() {
        return answer;
    }
    ended_when_not(answer, STREAM_RECHECK, move || {
        let (state, device) = (state.clone(), device.clone());
        async move { still_signed_in(&state, &device).await }
    })
}

/// Whether an open stream of `device`'s may go on. A check that fails ends nothing, or a busy disk
/// would cut a reply.
async fn still_signed_in(state: &AppState, device: &str) -> bool {
    match state.handshake.device_signed_in(device).await {
        Ok(true) => true,
        Ok(false) => {
            tracing::info!(
                target: "giap::trace",
                kind = "stream_ended_signed_out",
                device,
                "an open stream was ended: its device is no longer signed in"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                kind = "stream_recheck_failed",
                device,
                %error,
                "could not check whether an open stream's device is still signed in; it stays open"
            );
            true
        }
    }
}

/// `answer`, ended early if it is a stream and `still`, asked again after each `every`, says no. A
/// whole answer has been given by the time anything could change.
fn ended_when_not<F, Fut>(answer: Response, every: Duration, mut still: F) -> Response
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    if answer.body().size_hint().exact().is_some() {
        return answer;
    }
    let (parts, body) = answer.into_parts();
    let mut chunks = body.into_data_stream();
    let checked = async_stream::stream! {
        let mut recheck = tokio::time::interval(every);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is immediate, and the caller was only just checked.
        recheck.tick().await;
        loop {
            let chunk = tokio::select! {
                _ = recheck.tick() => None,
                chunk = chunks.next() => Some(chunk),
            };
            match chunk {
                Some(Some(chunk)) => yield chunk,
                Some(None) => break,
                None => {
                    if !still().await {
                        break;
                    }
                }
            }
        }
    };
    Response::from_parts(parts, Body::from_stream(checked))
}

#[cfg(test)]
mod tests;
