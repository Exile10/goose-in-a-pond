//! A token the Pond could not check is answered 503, never 401: a phone told its token is bad
//! renews or drops a session that is fine.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use pond_api::build_router;
use pond_core::security::ports::handshake::{
    Handshake, HandshakeRequest, HandshakeResponse, TokenCaller,
};
use tower::ServiceExt;

/// Fails one of the two look-ups, by the token presented.
struct FailingStore;

#[async_trait]
impl Handshake for FailingStore {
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
            "validate-fails" => anyhow::bail!("pool timed out"),
            "unknown" => Ok(false),
            _ => Ok(true),
        }
    }
    async fn caller_for_token(&self, token: &str) -> Result<Option<TokenCaller>> {
        match token {
            "caller-fails" => anyhow::bail!("pool timed out"),
            _ => Ok(Some(TokenCaller {
                client_id: "phone".into(),
                device_id: "phone".into(),
            })),
        }
    }
}

#[tokio::test]
async fn a_token_that_could_not_be_checked_is_not_called_invalid() {
    let built = pond_api::test_support::app_state().await;
    let mut state = built.state;
    state.handshake = Arc::new(FailingStore);
    let router = build_router(
        Arc::new(state),
        std::path::PathBuf::from("pond-desktop/dist"),
    );
    for (token, expected) in [
        ("validate-fails", StatusCode::SERVICE_UNAVAILABLE),
        ("caller-fails", StatusCode::SERVICE_UNAVAILABLE),
        ("unknown", StatusCode::UNAUTHORIZED),
        ("good", StatusCode::OK),
    ] {
        let request = Request::builder()
            .uri("/api/v1/developer/debug")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{token}");
    }
}
