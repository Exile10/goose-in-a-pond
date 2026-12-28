//! Driven port: requests that a paired device become a household member's
//! ([`crate::user_data::domain::device_link`]).

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::user_data::domain::device_link::{DeviceLinkRequest, LinkAnswer};

/// The link requests a pond keeps. A device has at most one open request: asking again replaces it.
#[async_trait]
pub trait DeviceLinkRequests: Send + Sync {
    /// Store `request`, closing any request the same device still has open.
    async fn open(&self, request: &DeviceLinkRequest) -> Result<()>;

    /// Requests still open at `now`, oldest first.
    async fn open_requests(&self, now: DateTime<Utc>) -> Result<Vec<DeviceLinkRequest>>;

    /// The request with this id while it is open at `now`; `None` once answered or expired.
    async fn open_request(&self, id: &str, now: DateTime<Utc>)
        -> Result<Option<DeviceLinkRequest>>;

    /// Record the answer from `by_device` and, for a yes, make the device the member's, in one
    /// step: nobody reads the request as over while the device is still nobody's. Of two answers
    /// racing one takes effect, and a yes never takes a device that is already somebody's.
    async fn close(
        &self,
        id: &str,
        approved: bool,
        by_device: &str,
        now: DateTime<Utc>,
    ) -> Result<LinkAnswer>;
}
