//! In-memory `DeviceLinkRequests` for tests.

use std::collections::HashSet;
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::user_data::domain::device_link::{DeviceLinkRequest, LinkAnswer};
use crate::user_data::ports::device_link::DeviceLinkRequests;

/// Keeps open requests in memory; an answered one is removed, as the store closes it.
#[derive(Default)]
pub struct MockDeviceLinkRequests {
    open: Mutex<Vec<DeviceLinkRequest>>,
    /// Devices a yes has made somebody's.
    linked: Mutex<HashSet<String>>,
}

#[async_trait]
impl DeviceLinkRequests for MockDeviceLinkRequests {
    async fn open(&self, request: &DeviceLinkRequest) -> Result<()> {
        let mut open = self.open.lock().unwrap();
        open.retain(|r| r.device_id != request.device_id);
        open.push(request.clone());
        Ok(())
    }

    async fn open_requests(&self, now: DateTime<Utc>) -> Result<Vec<DeviceLinkRequest>> {
        Ok(self
            .open
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.is_open(now))
            .cloned()
            .collect())
    }

    async fn open_request(
        &self,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<DeviceLinkRequest>> {
        Ok(self
            .open
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.id == id && r.is_open(now))
            .cloned())
    }

    async fn close(
        &self,
        id: &str,
        approved: bool,
        _by_device: &str,
        now: DateTime<Utc>,
    ) -> Result<LinkAnswer> {
        let mut open = self.open.lock().unwrap();
        let Some(at) = open.iter().position(|r| r.id == id && r.is_open(now)) else {
            return Ok(LinkAnswer::NotOpen);
        };
        let request = open.remove(at);
        if approved && !self.linked.lock().unwrap().insert(request.device_id) {
            return Ok(LinkAnswer::AlreadyLinked);
        }
        Ok(LinkAnswer::Recorded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn request(id: &str, device: &str, now: DateTime<Utc>) -> DeviceLinkRequest {
        DeviceLinkRequest::new(
            id.into(),
            device.into(),
            "Pond dashboard".into(),
            "emmanuel".into(),
            now,
        )
    }

    #[tokio::test]
    async fn asking_again_replaces_a_devices_open_request() {
        let store = MockDeviceLinkRequests::default();
        let now = Utc::now();
        store.open(&request("r1", "dash", now)).await.unwrap();
        store.open(&request("r2", "dash", now)).await.unwrap();
        let open = store.open_requests(now).await.unwrap();
        assert_eq!(
            open.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["r2"]
        );
    }

    #[tokio::test]
    async fn a_request_is_answered_once_and_not_after_it_expires() {
        let store = MockDeviceLinkRequests::default();
        let now = Utc::now();
        store.open(&request("r1", "dash", now)).await.unwrap();
        assert_eq!(
            store.close("r1", true, "phone", now).await.unwrap(),
            LinkAnswer::Recorded
        );
        assert_eq!(
            store.close("r1", true, "phone", now).await.unwrap(),
            LinkAnswer::NotOpen,
            "no second answer"
        );
        store.open(&request("r2", "dash", now)).await.unwrap();
        let later = now + Duration::minutes(11);
        assert!(store.open_request("r2", later).await.unwrap().is_none());
        assert_eq!(
            store.close("r2", true, "phone", later).await.unwrap(),
            LinkAnswer::NotOpen,
            "expired"
        );
        assert_eq!(
            store.close("r2", true, "phone", now).await.unwrap(),
            LinkAnswer::AlreadyLinked,
            "the first yes made it somebody's"
        );
    }
}
