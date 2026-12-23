//! Consent turned off between two tries of a lost camera. In a file of its own for the reason
//! `lost_camera.rs` gives.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pond_adapters_vision::{LiveCameraRegistry, SupervisorTiming, VisionSupervisor};
use pond_core::shared::services::in_process_event_bus::InProcessEventBus;
use pond_core::user_data::domain::settings::Settings;
use pond_core::user_data::mocks::mock_sensor::MockCameraStorage;
use pond_core::user_data::mocks::mock_settings::MockSettingsRepository;
use pond_core::user_data::ports::settings::SettingsRepository;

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

#[tokio::test]
async fn consent_turned_off_between_two_tries_is_logged_once_with_its_reason() {
    let logged = Logged::default();
    let writer = logged.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let on = Settings {
        vision_enabled: true,
        cameras_enabled: true,
        vision_camera_url: "http://mac.local:8090/cam.mjpg".into(),
        ..Settings::default()
    };
    let settings = Arc::new(MockSettingsRepository::new());
    settings.update(&on).await.unwrap();
    let household = settings.clone();
    let supervisor = VisionSupervisor::new(
        settings,
        Arc::new(MockCameraStorage::new()),
        Arc::new(InProcessEventBus::new()),
        LiveCameraRegistry::new(),
    )
    // The next try comes long before a watch would look at the settings again.
    .with_timing(SupervisorTiming {
        poll: Duration::from_millis(200),
        backoff_min: Duration::from_millis(1),
        backoff_max: Duration::from_millis(1),
    })
    .with_source_opener(Arc::new(move |_| {
        let household = household.clone();
        let off = Settings {
            cameras_enabled: false,
            ..on.clone()
        };
        Box::pin(async move {
            household.update(&off).await?;
            Err(anyhow::anyhow!("no route to host"))
        })
    }));
    let task = tokio::spawn(supervisor.run());
    // Long enough for the idle camera to be looked at again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    task.abort();

    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let stops: Vec<_> = text
        .lines()
        .filter(|l| l.contains("vision supervisor stopped the camera pipeline"))
        .collect();
    assert_eq!(stops.len(), 1, "{text}");
    assert!(stops[0].contains("camera consent turned off"), "{text}");
}
