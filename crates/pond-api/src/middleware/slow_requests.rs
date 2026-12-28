//! A warning for each request whose answer was slow to begin.
//!
//! A phone gives up on a request after 15 s and may then say the Pond is away, so a busy Pond has
//! to be visible in its own log. The line carries the route's template, never the path, query or
//! body, which can hold ids and tokens.

use std::time::{Duration, Instant};

use axum::{
    extract::{MatchedPath, Request},
    http::Method,
    middleware::Next,
    response::Response,
};

/// Response headers later than this are worth a line in the log.
pub const SLOW_AFTER: Duration = Duration::from_secs(2);

/// Routes that answer only once a device, a person, a model or an installer is done, so taking
/// seconds says nothing about the Pond. Paths are under `/api/v1`.
pub(super) const WAITS_BY_DESIGN: &[(Method, &str)] = &[
    (Method::GET, "/connections/wifi/networks"),
    (Method::POST, "/connections/wifi/join"),
    (Method::POST, "/connections/bluetooth/scan"),
    (Method::POST, "/connections/bluetooth/connect"),
    (Method::GET, "/devices/discovered"),
    (Method::POST, "/devices/commission"),
    (Method::POST, "/extensions"),
    (Method::POST, "/extensions/{name}/secrets"),
    (Method::POST, "/marketplace/{id}/install"),
    (Method::POST, "/chat"),
    (Method::POST, "/recipes/{name}/run"),
    (Method::POST, "/sessions/{session_id}/compact"),
    (Method::POST, "/sessions/retitle"),
    (Method::POST, "/sessions/{session_id}/retitle"),
    (Method::POST, "/tools/invoke"),
    (Method::POST, "/mcp/tools/call"),
    (Method::POST, "/context/sync"),
    (Method::POST, "/models/{category}/{name}/activate"),
    (Method::POST, "/audio/devices/test"),
    (Method::POST, "/test/speak"),
    (Method::POST, "/transcribe"),
    (Method::POST, "/tts"),
    (Method::POST, "/voice/tts/apply"),
    (Method::POST, "/voice/tts/prewarm"),
    (Method::POST, "/voice/sample"),
    (Method::POST, "/voice/calibrate"),
];

fn waits_by_design(method: &Method, route: &str) -> bool {
    let route = route.strip_prefix("/api/v1").unwrap_or(route);
    WAITS_BY_DESIGN
        .iter()
        .any(|(m, path)| m == method && *path == route)
}

/// One request being timed. Reports when dropped, so a request whose client gave up, which drops
/// the handler before it answers, is reported too.
struct Timed {
    method: Method,
    route: Option<MatchedPath>,
    started: Instant,
    status: Option<u16>,
}

impl Drop for Timed {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        let route = self.route.as_ref().map_or("unmatched", MatchedPath::as_str);
        if elapsed <= SLOW_AFTER || waits_by_design(&self.method, route) {
            return;
        }
        tracing::warn!(
            kind = "slow_response",
            method = %self.method,
            route,
            elapsed_ms = elapsed.as_millis() as u64,
            answered = self.status.is_some(),
            status = self.status,
            "a request waited too long for its answer to begin"
        );
    }
}

/// Times a request up to its response headers. Belongs outside authentication, whose database
/// reads are part of the wait; a stream's body is not timed.
pub async fn warn_when_slow(request: Request, next: Next) -> Response {
    let mut timed = Timed {
        method: request.method().clone(),
        route: request.extensions().get::<MatchedPath>().cloned(),
        started: Instant::now(),
        status: None,
    };
    let response = next.run(request).await;
    timed.status = Some(response.status().as_u16());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_method_and_route_may_take_long() {
        assert!(waits_by_design(&Method::POST, "/api/v1/extensions"));
        assert!(!waits_by_design(&Method::GET, "/api/v1/extensions"));
        assert!(!waits_by_design(&Method::GET, "/api/v1/health"));
        assert!(!waits_by_design(&Method::POST, "unmatched"));
    }
}
