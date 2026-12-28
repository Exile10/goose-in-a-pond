//! Every configured camera with its real state, for whoever shows, offers or names cameras: the
//! status and camera routes, and the chat tools. A camera that is gone is in the list and says so.

use pond_core::user_data::domain::settings::Settings;
use pond_core::user_data::domain::vision as policy;

use crate::discovery::CameraConnection;
use crate::live_feed::{LiveCameraRegistry, SupervisorStatus, VisionState};
use crate::supervisor::redact_source;

/// One configured camera and how it is doing now.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraView {
    pub id: String,
    /// Whether it is the main camera (`vision_camera_url`, else one that was found).
    pub main: bool,
    pub state: VisionState,
    /// Its address without its login; `None` for a home with no camera configured or found.
    pub source: Option<String>,
    pub connection: Option<CameraConnection>,
    /// The supervisor's own word on it.
    pub status: SupervisorStatus,
}

impl CameraView {
    /// Whether it may be offered for viewing. A network camera stays offered through a short
    /// outage, so a dropped connection does not make it flicker.
    pub fn connected(&self) -> bool {
        match self.state {
            VisionState::Starting | VisionState::Running => true,
            VisionState::Reconnecting => self.connection == Some(CameraConnection::Network),
            _ => false,
        }
    }

    /// Whether there is a camera at all, rather than only the name one would have.
    pub fn exists(&self) -> bool {
        self.source.is_some()
    }
}

/// The state to report: the stored switches win over a supervisor that has not caught up yet.
pub fn reported_state(settings: &Settings, supervisor: &SupervisorStatus) -> VisionState {
    if !settings.cameras_enabled {
        VisionState::ConsentOff
    } else if !settings.vision_enabled {
        VisionState::Off
    } else if matches!(supervisor.state, VisionState::Off | VisionState::ConsentOff) {
        VisionState::Starting
    } else {
        supervisor.state
    }
}

/// Every camera `settings` lists, main first.
pub fn camera_views(settings: &Settings, registry: &LiveCameraRegistry) -> Vec<CameraView> {
    let main = policy::camera_id(settings);
    let extras = policy::normalize_extra_cameras(&settings.vision_extra_cameras, &main);
    std::iter::once((main, settings.vision_camera_url.trim().to_string(), true))
        .chain(extras.into_iter().map(|c| (c.id, c.url, false)))
        .map(|(id, address, main)| {
            let status = registry.camera_status(&id).unwrap_or_default();
            let source = match address.is_empty() {
                true => status.source.clone(),
                false => Some(redact_source(&address)),
            };
            CameraView {
                state: reported_state(settings, &status),
                connection: source.as_deref().map(CameraConnection::of),
                id,
                main,
                source,
                status,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> Settings {
        Settings {
            cameras_enabled: true,
            vision_enabled: true,
            vision_camera_id: "c920".into(),
            vision_camera_url: "/dev/v4l/by-id/usb-C920-video-index0".into(),
            vision_extra_cameras: vec![policy::CameraSource {
                id: "yard".into(),
                url: "rtsp://ann:duck@yard/live".into(),
                audio_url: String::new(),
                listen_for_deliveries: false,
            }],
            ..Settings::default()
        }
    }

    #[test]
    fn each_camera_reports_its_own_state_and_only_a_reachable_one_is_offered() {
        let registry = LiveCameraRegistry::new();
        let set = |id: &str, state| registry.update_camera(id, |s| s.state = state);
        let seen = || -> Vec<(bool, VisionState, bool)> {
            camera_views(&enabled(), &registry)
                .iter()
                .map(|c| (c.main, c.state, c.connected()))
                .collect()
        };
        set("c920", VisionState::Disconnected);
        set("yard", VisionState::Running);
        assert_eq!(
            seen(),
            [
                (true, VisionState::Disconnected, false),
                (false, VisionState::Running, true)
            ]
        );
        // A short outage hides a plugged-in camera and not a network one.
        set("c920", VisionState::Reconnecting);
        set("yard", VisionState::Reconnecting);
        let offered: Vec<bool> = seen().iter().map(|c| c.2).collect();
        assert_eq!(offered, [false, true]);
        set("yard", VisionState::Disconnected);
        assert!(!seen()[1].2);
    }

    #[test]
    fn no_login_is_shown_and_a_home_with_no_camera_has_none() {
        let registry = LiveCameraRegistry::new();
        let views = camera_views(&enabled(), &registry);
        assert_eq!(views[1].source.as_deref(), Some("rtsp://***@yard/live"));

        let none = Settings {
            vision_camera_url: String::new(),
            vision_extra_cameras: Vec::new(),
            ..enabled()
        };
        registry.update_camera("c920", |s| s.state = VisionState::NoCamera);
        let views = camera_views(&none, &registry);
        assert_eq!(views.len(), 1);
        assert!(!views[0].exists() && !views[0].connected());
    }

    #[test]
    fn a_switch_that_is_off_is_every_cameras_state() {
        let registry = LiveCameraRegistry::new();
        registry.update_camera("yard", |s| s.state = VisionState::Running);
        let off = Settings {
            cameras_enabled: false,
            ..enabled()
        };
        for camera in camera_views(&off, &registry) {
            assert_eq!(camera.state, VisionState::ConsentOff);
            assert!(!camera.connected());
        }
    }
}
