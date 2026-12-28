//! A request whose answer is slow to begin leaves one line, naming the route and nothing private.
//! Its own binary, because the capturing subscriber must be the process's only one.

use std::io::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use pond_api::build_router;
use pond_core::security::ports::handshake::{
    Handshake, HandshakeRequest, HandshakeResponse, TokenCaller,
};
use tower::ServiceExt;

/// Formats every warning into one buffer, fields included.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Capture {
    /// The slow-request lines so far, emptying the buffer.
    fn take(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|line| line.contains("slow_response"))
            .map(str::to_owned)
            .collect()
    }
}

/// Checks a token as slowly as the token asks.
struct SlowStore;

#[async_trait]
impl Handshake for SlowStore {
    async fn revoke_device(&self, _: &str) -> Result<u64> {
        Ok(0)
    }
    async fn handshake(&self, _: HandshakeRequest) -> Result<HandshakeResponse> {
        anyhow::bail!("pairing is not used here")
    }
    async fn revoke_token(&self, _: &str) -> Result<()> {
        anyhow::bail!("revocation is not used here")
    }
    async fn validate_token(&self, token: &str) -> Result<bool> {
        match token {
            "slow" => tokio::time::sleep(Duration::from_millis(2100)).await,
            "stuck" => tokio::time::sleep(Duration::from_secs(60)).await,
            _ => (),
        }
        Ok(true)
    }
    async fn caller_for_token(&self, _: &str) -> Result<Option<TokenCaller>> {
        Ok(Some(TokenCaller {
            client_id: "phone".into(),
            device_id: "phone".into(),
        }))
    }
}

fn ask(token: &str) -> Request<Body> {
    Request::builder()
        .uri("/api/v1/sessions/private-id/messages?note=private-note")
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

/// The current-thread runtime keeps the requests on this thread, where the subscriber is.
#[tokio::test(flavor = "current_thread")]
async fn a_slow_token_check_leaves_one_line_without_ids_query_or_token() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let built = pond_api::test_support::app_state().await;
    let mut state = built.state;
    state.handshake = Arc::new(SlowStore);
    let router = build_router(
        Arc::new(state),
        std::path::PathBuf::from("pond-desktop/dist"),
    );

    let quick = router.clone().oneshot(ask("quick")).await.unwrap();
    assert_ne!(quick.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(capture.take(), Vec::<String>::new());

    router.clone().oneshot(ask("slow")).await.unwrap();
    let answered = capture.take();
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert!(answered[0].contains("answered=true"), "{answered:?}");

    // A phone that gives up drops the request before it is answered.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(2300),
        router.clone().oneshot(ask("stuck")),
    )
    .await;
    assert!(gave_up.is_err());
    let abandoned = capture.take();
    assert_eq!(abandoned.len(), 1, "{abandoned:?}");
    assert!(abandoned[0].contains("answered=false"), "{abandoned:?}");

    for line in [&answered[0], &abandoned[0]] {
        assert!(
            line.contains("/api/v1/sessions/{session_id}/messages"),
            "{line}"
        );
        assert!(line.contains("elapsed_ms="), "{line}");
        for private in ["private-id", "private-note", "Bearer", "stuck"] {
            assert!(!line.contains(private), "{private} reached the log: {line}");
        }
    }
}
