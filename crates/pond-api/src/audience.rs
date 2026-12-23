//! Who each route is for. Two audiences are enforced here, in front of the handlers; the test lists
//! in `audience/tests.rs` name everyone else's, and fail for a route that is in none of them.

use std::sync::Arc;

use axum::extract::{FromRequestParts, MatchedPath, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::services::household_permission::{
    may_change_household, may_read_logs, PermissionDecision,
};

use crate::member_access::{caller_role, Caller};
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

/// The decision for this route's audience, or `None` when its handler decides.
fn enforced(route: &str) -> Option<fn(Option<Role>) -> PermissionDecision> {
    if OWNER.contains(&route) {
        Some(may_read_logs)
    } else if HOUSEHOLD.contains(&route) {
        Some(may_change_household)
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
    if let Some((route, decide)) = route.and_then(|r| enforced(&r).map(|decide| (r, decide))) {
        let Ok(caller) = Caller::from_request_parts(&mut parts, &state).await;
        if let PermissionDecision::Denied {
            reason,
            grantable_by,
        } = decide(caller_role(&state, &caller).await)
        {
            tracing::warn!(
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
    }
    next.run(Request::from_parts(parts, body)).await
}

#[cfg(test)]
mod tests;
