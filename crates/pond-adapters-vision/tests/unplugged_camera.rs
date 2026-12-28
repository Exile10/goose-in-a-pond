//! What a camera that is unplugged and plugged back in leaves in the log. In a file of its own for
//! the reason `lost_camera.rs` gives.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use pond_adapters_vision::{
    CapturePath, DiscoveredCamera, LiveCameraRegistry, OpenedSource, SupervisorTiming,
    VisionSupervisor,
};
use pond_core::shared::services::in_process_event_bus::InProcessEventBus;
use pond_core::user_data::domain::settings::Settings;
use pond_core::user_data::domain::vision::{CapturedFrame, Frame};
use pond_core::user_data::mocks::mock_sensor::MockCameraStorage;
use pond_core::user_data::mocks::mock_settings::MockSettingsRepository;
use pond_core::user_data::ports::settings::SettingsRepository;
use pond_core::user_data::ports::vision::FrameSource;

/// Everything logged at info and above, as text.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    fn count(&self, what: &str) -> usize {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines().filter(|l| l.contains(what)).count()
    }
}

const NODE: &str = "/dev/video0";
const ADDRESS: &str = "/dev/v4l/by-id/usb-C920-video-index0";

struct Camera;

#[async_trait]
impl FrameSource for Camera {
    async fn next_frame(&mut self) -> anyhow::Result<Option<CapturedFrame>> {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Ok(Some(CapturedFrame::Raw(Frame {
            width: 8,
            height: 8,
            rgb: vec![10; Frame::expected_len(8, 8)],
            captured_at: Utc::now(),
        })))
    }
}

fn c920() -> DiscoveredCamera {
    DiscoveredCamera {
        path: NODE.into(),
        name: "C920".into(),
        index: 0,
        usb: true,
        by_id: Some(ADDRESS.into()),
        by_path: None,
        id_shared: false,
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..300 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn an_unplugged_camera_is_warned_about_once_and_an_empty_home_never() {
    let logged = Logged::default();
    let writer = logged.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let settings = Arc::new(MockSettingsRepository::new());
    settings
        .update(&Settings {
            vision_enabled: true,
            cameras_enabled: true,
            vision_camera_id: "porch".into(),
            vision_camera_url: String::new(),
            ..Settings::default()
        })
        .await
        .unwrap();
    let there = Arc::new(Mutex::new(false));
    let (listed, looked_up) = (there.clone(), there.clone());
    let registry = LiveCameraRegistry::new();
    let supervisor = VisionSupervisor::new(
        settings,
        Arc::new(MockCameraStorage::new()),
        Arc::new(InProcessEventBus::new()),
        registry.clone(),
    )
    .with_timing(SupervisorTiming {
        poll: Duration::from_millis(20),
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(40),
    })
    .with_discovery(Arc::new(move || match *listed.lock().unwrap() {
        true => vec![c920()],
        false => Vec::new(),
    }))
    .with_node_lookup(Arc::new(move |source: &str| {
        let found = *looked_up.lock().unwrap() && [NODE, ADDRESS].contains(&source);
        found.then(|| NODE.to_string())
    }))
    .with_source_opener(Arc::new(|_| {
        Box::pin(async {
            Ok(OpenedSource {
                source: Box::new(Camera),
                capture: CapturePath::Software,
            })
        })
    }));
    let task = tokio::spawn(supervisor.run());

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        logged.0.lock().unwrap().is_empty(),
        "a home with no camera has nothing to say"
    );

    *there.lock().unwrap() = true;
    until("live", || registry.is_live("porch")).await;
    *there.lock().unwrap() = false;
    until("lost", || logged.count("camera lost") > 0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    *there.lock().unwrap() = true;
    until("back", || logged.count("camera is back") > 0).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    task.abort();

    assert_eq!(logged.count(" WARN "), 1);
    assert_eq!(logged.count("camera lost"), 1);
    assert_eq!(logged.count("camera is back"), 1);
    assert_eq!(logged.count("stored the plugged-in camera"), 1);
}
