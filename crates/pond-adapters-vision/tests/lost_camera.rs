//! What a camera that is switched off for a while leaves in the log. One test in a file of its own,
//! because `tracing` remembers a line another test's thread reached first as switched off.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use pond_adapters_vision::{
    CapturePath, LiveCameraRegistry, OpenFuture, OpenedSource, SupervisorTiming, VisionSupervisor,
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

/// A camera that opens, then gives `pictures` and fails.
struct Camera {
    pictures: usize,
}

#[async_trait]
impl FrameSource for Camera {
    async fn next_frame(&mut self) -> anyhow::Result<Option<CapturedFrame>> {
        if self.pictures == 0 {
            anyhow::bail!("connection refused");
        }
        self.pictures -= 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
        Ok(Some(CapturedFrame::Raw(Frame {
            width: 8,
            height: 8,
            rgb: vec![10; Frame::expected_len(8, 8)],
            captured_at: Utc::now(),
        })))
    }
}

fn opened(pictures: usize) -> OpenFuture {
    Box::pin(async move {
        Ok(OpenedSource {
            source: Box::new(Camera { pictures }),
            capture: CapturePath::Software,
        })
    })
}

#[tokio::test]
async fn a_camera_switched_off_is_warned_about_once_a_reason_and_its_return_is_logged_once() {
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
            vision_camera_url: "http://mac.local:8090/cam.mjpg".into(),
            ..Settings::default()
        })
        .await
        .unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let tries = attempts.clone();
    let supervisor = VisionSupervisor::new(
        settings,
        Arc::new(MockCameraStorage::new()),
        Arc::new(InProcessEventBus::new()),
        LiveCameraRegistry::new(),
    )
    .with_timing(SupervisorTiming {
        poll: Duration::from_millis(20),
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(40),
    })
    .with_source_opener(Arc::new(move |_| {
        match tries.fetch_add(1, Ordering::SeqCst) {
            0 => opened(3),
            1..=3 => Box::pin(async { Err(anyhow::anyhow!("no route to host")) }),
            4..=6 => opened(0),
            _ => opened(usize::MAX),
        }
    }));
    let task = tokio::spawn(supervisor.run());

    for _ in 0..300 {
        if logged.count("camera is back") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Long enough for a second line, were there one.
    tokio::time::sleep(Duration::from_millis(100)).await;
    task.abort();

    assert_eq!(attempts.load(Ordering::SeqCst), 8);
    // Once for each of the two reasons.
    assert_eq!(logged.count("camera lost"), 2);
    assert_eq!(logged.count(" WARN "), 2);
    assert_eq!(logged.count("camera is back"), 1);
    assert_eq!(logged.count("failed_tries=7"), 1);
    // Once for each time it gave pictures, never for the tries between.
    assert_eq!(logged.count("started the camera pipeline"), 1);
    assert_eq!(logged.count("vision pipeline started"), 2);
    assert_eq!(logged.count("vision pipeline stopped"), 1);
}
