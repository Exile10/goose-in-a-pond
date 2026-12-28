//! Keeps a capture pipeline per camera matched to the stored settings: starts it, restarts it
//! when a capture setting changes or the stream dies, and stops it when vision or camera consent
//! is off. The main camera is `vision_camera_url`, else one discovered; each of
//! `vision_extra_cameras` runs beside it and stops when it leaves the list. Every camera has a
//! status of its own.
//!
//! A plugged-in camera is looked for at every poll. One nobody listed is added to the settings, and
//! one that is unplugged keeps its entry, says so, and starts again when it is back.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use pond_core::shared::ports::event_bus::EventBus;
use pond_core::user_data::domain::settings::Settings;
use pond_core::user_data::domain::vision as policy;
use pond_core::user_data::ports::camera_storage::CameraStorage;
use pond_core::user_data::ports::profile::ProfileRepository;
use pond_core::user_data::ports::settings::SettingsRepository;
use pond_core::user_data::ports::vision::{ParcelJudge, VisionClassifier};
use pond_core::user_data::services::face_recognition_slot::FaceRecognitionSlot;

use crate::annotate::KnownPerson;
use crate::capture::{OpenFuture, OpenedSource};
use crate::discovery::{CameraConnection, DiscoveredCamera};
use crate::ffmpeg_source::CaptureConfig;
use crate::live_feed::{
    CapturePath, LiveCameraRegistry, SourceKind, SupervisorStatus, VisionState,
};
use crate::motion::MotionConfig;
use crate::outage::Outage;
use crate::pipeline::{run_vision_pipeline, VisionPipelineConfig, FRAME_TIMEOUT};
use crate::plugged::{self, Change, Look};
use crate::snapshot::SnapshotConfig;

/// How often settings are re-read; also the longest a revoked consent keeps a camera open.
pub const SETTINGS_POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const RECONNECT_BACKOFF_MIN: Duration = Duration::from_secs(2);
pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How long a lost network camera is still offered for viewing: long enough for a dropped
/// connection to come back unnoticed.
pub const NETWORK_GRACE: Duration = Duration::from_secs(30);

/// What the status says of a camera whose device is not there.
const NOT_PLUGGED_IN: &str = "the camera is not plugged in";

/// How many polls a camera waits for another entry to let go of its device, as when it is renamed.
const POLLS_FOR_A_HELD_DEVICE: u32 = 3;

/// Opens a frame source for a capture config; injected so tests need no ffmpeg or camera.
pub type SourceOpener = Arc<dyn Fn(CaptureConfig) -> OpenFuture + Send + Sync>;
/// Lists the local cameras that are there now.
pub type CameraDiscovery = Arc<dyn Fn() -> Vec<DiscoveredCamera> + Send + Sync>;
/// The node a device address leads to now, or `None` when nothing is plugged in there.
pub type NodeLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Debug, Clone, Copy)]
pub struct SupervisorTiming {
    pub poll: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
}

impl Default for SupervisorTiming {
    fn default() -> Self {
        Self {
            poll: SETTINGS_POLL_INTERVAL,
            backoff_min: RECONNECT_BACKOFF_MIN,
            backoff_max: RECONNECT_BACKOFF_MAX,
        }
    }
}

/// What a running pipeline was started with; a difference in any field means a restart.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureSpec {
    pub source: String,
    pub source_kind: SourceKind,
    pub camera_id: String,
    pub fps: u32,
    pub motion_threshold: f64,
}

impl CaptureSpec {
    /// `node` is where a device answers now, which the capture tools read the kind of camera from.
    fn capture_config(&self, node: Option<&str>) -> CaptureConfig {
        CaptureConfig {
            input: node.unwrap_or(&self.source).to_string(),
            fps: self.fps,
            ..Default::default()
        }
    }

    fn pipeline_config(
        &self,
        snapshots: Option<SnapshotConfig>,
        parcel_judge: Option<Arc<dyn ParcelJudge>>,
        frame_timeout: Duration,
    ) -> VisionPipelineConfig {
        VisionPipelineConfig {
            camera_id: self.camera_id.clone(),
            motion: MotionConfig {
                changed_fraction: self.motion_threshold,
                min_reference_age: crate::motion::min_reference_age(self.fps),
                ..Default::default()
            },
            min_event_interval: None,
            snapshots,
            parcel_judge,
            frame_timeout,
        }
    }

    fn is_network(&self) -> bool {
        CameraConnection::of(&self.source) == CameraConnection::Network
    }
}

/// What the settings ask the supervisor to do right now.
#[derive(Debug, Clone, PartialEq)]
pub enum DesiredCapture {
    ConsentOff,
    VisionOff,
    NoCamera,
    Capture(CaptureSpec),
}

impl DesiredCapture {
    fn idle_state(&self) -> Option<VisionState> {
        match self {
            DesiredCapture::ConsentOff => Some(VisionState::ConsentOff),
            DesiredCapture::VisionOff => Some(VisionState::Off),
            DesiredCapture::NoCamera => Some(VisionState::NoCamera),
            DesiredCapture::Capture(_) => None,
        }
    }
}

/// Consent first: with cameras off nothing is opened, not even for discovery.
pub fn desired_capture(
    settings: &Settings,
    discover: impl FnOnce() -> Option<String>,
) -> DesiredCapture {
    if !settings.cameras_enabled {
        return DesiredCapture::ConsentOff;
    }
    if !settings.vision_enabled {
        return DesiredCapture::VisionOff;
    }
    let configured = settings.vision_camera_url.trim();
    let (source, source_kind) = if !configured.is_empty() {
        (configured.to_string(), SourceKind::Configured)
    } else if let Some(found) = discover() {
        (found, SourceKind::Discovered)
    } else {
        return DesiredCapture::NoCamera;
    };
    DesiredCapture::Capture(CaptureSpec {
        source,
        source_kind,
        camera_id: policy::camera_id(settings),
        fps: policy::clamp_fps(settings.vision_fps),
        motion_threshold: policy::clamp_motion_threshold(settings.vision_motion_threshold),
    })
}

/// Which camera a supervisor loop keeps running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CameraSlot {
    /// `vision_camera_url`, else a discovered camera.
    Main,
    /// One of `vision_extra_cameras`, by its id.
    Extra(String),
}

/// What the settings ask of extra camera `id`: [`DesiredCapture::NoCamera`] once it has left the
/// list. Consent and the vision switch govern it as they do the main camera; it shares the main
/// camera's frame rate and motion sensitivity.
pub(crate) fn desired_extra_capture(settings: &Settings, id: &str) -> DesiredCapture {
    if !settings.cameras_enabled {
        return DesiredCapture::ConsentOff;
    }
    if !settings.vision_enabled {
        return DesiredCapture::VisionOff;
    }
    let extras = policy::normalize_extra_cameras(
        &settings.vision_extra_cameras,
        &policy::camera_id(settings),
    );
    let Some(camera) = extras.into_iter().find(|c| c.id == id) else {
        return DesiredCapture::NoCamera;
    };
    DesiredCapture::Capture(CaptureSpec {
        source: camera.url,
        source_kind: SourceKind::Configured,
        camera_id: camera.id,
        fps: policy::clamp_fps(settings.vision_fps),
        motion_threshold: policy::clamp_motion_threshold(settings.vision_motion_threshold),
    })
}

/// Why a running pipeline must stop or restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureChange {
    ConsentRevoked,
    VisionDisabled,
    CameraGone,
    SourceChanged,
    CameraIdChanged,
    FpsChanged,
    MotionThresholdChanged,
}

impl CaptureChange {
    /// A restart keeps capturing with the new values; otherwise capture stops.
    pub fn restarts(&self) -> bool {
        !matches!(
            self,
            CaptureChange::ConsentRevoked
                | CaptureChange::VisionDisabled
                | CaptureChange::CameraGone
        )
    }

    /// The old camera's frames would be stale or no longer allowed.
    fn clears_feed(&self) -> bool {
        !matches!(
            self,
            CaptureChange::SourceChanged
                | CaptureChange::FpsChanged
                | CaptureChange::MotionThresholdChanged
        )
    }

    pub fn reason(&self) -> &'static str {
        match self {
            CaptureChange::ConsentRevoked => "camera consent turned off",
            CaptureChange::VisionDisabled => "vision turned off",
            CaptureChange::CameraGone => "no camera configured or discovered",
            CaptureChange::SourceChanged => "camera address changed",
            CaptureChange::CameraIdChanged => "camera name changed",
            CaptureChange::FpsChanged => "frame rate changed",
            CaptureChange::MotionThresholdChanged => "motion sensitivity changed",
        }
    }
}

/// `None` leaves the running pipeline alone.
pub fn capture_change(running: &CaptureSpec, desired: &DesiredCapture) -> Option<CaptureChange> {
    let next = match desired {
        DesiredCapture::ConsentOff => return Some(CaptureChange::ConsentRevoked),
        DesiredCapture::VisionOff => return Some(CaptureChange::VisionDisabled),
        DesiredCapture::NoCamera => return Some(CaptureChange::CameraGone),
        DesiredCapture::Capture(next) => next,
    };
    if next.source != running.source {
        Some(CaptureChange::SourceChanged)
    } else if next.camera_id != running.camera_id {
        Some(CaptureChange::CameraIdChanged)
    } else if next.fps != running.fps {
        Some(CaptureChange::FpsChanged)
    } else if next.motion_threshold != running.motion_threshold {
        Some(CaptureChange::MotionThresholdChanged)
    } else {
        None
    }
}

/// What a stream address's settings may be called and still be shown; any other may be a login.
const SHOWN_PARAMS: [&str; 8] = [
    "ch",
    "channel",
    "stream",
    "subtype",
    "resolution",
    "width",
    "height",
    "fps",
];

/// Whether `param` may be shown as it is: a stream's own setting, with a value too plain to hold
/// another one.
fn is_shown(param: &str) -> bool {
    param.split_once('=').is_some_and(|(name, value)| {
        SHOWN_PARAMS.contains(&name.to_ascii_lowercase().as_str())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    })
}

/// What `param` holds after its name, or `None` when it has no name: base64 ends in `=` too.
fn value_of(param: &str) -> Option<(&str, &str)> {
    param
        .split_once('=')
        .filter(|(_, value)| value.chars().any(|c| c != '='))
}

/// `name=value` with the value hidden, unless it [`is_shown`]; hidden whole when nothing names it.
fn redact_param(param: &str) -> String {
    match value_of(param) {
        _ if param.is_empty() || is_shown(param) => param.to_string(),
        Some((name, _)) => format!("{name}=***"),
        None => "***".to_string(),
    }
}

/// `source` as its scheme with the slashes after it, however many were typed, and the rest. `None`
/// for a device or a file, which has no login.
fn address_parts(source: &str) -> Option<(&str, &str)> {
    let is_scheme = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    };
    let slashes = match source.find(":/") {
        Some(at) if is_scheme(&source[..at]) => at + 1,
        // Typed without its scheme, which the camera refuses and which is stored all the same.
        _ if source.starts_with('/') && !source.starts_with("//") => return None,
        _ => 0,
    };
    let rest = source[slashes..].trim_start_matches('/');
    Some((&source[..source.len() - rest.len()], rest))
}

/// Where the login at the start of `rest` ends, at its `@`. A login may hold `/`, `?` and `#`
/// unescaped, so it ends at the last `@` when there could be one at all. What follows a `:` may be
/// a port or the start of a password, and is taken for the password.
fn login_ends(rest: &str) -> Option<usize> {
    let at = rest.rfind('@')?;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let has_login = authority.contains('@') || (!rest.starts_with('[') && rest[..at].contains(':'));
    has_login.then_some(at)
}

/// Whether `source` holds a login that [`redact_source`] hid, so it is no whole address. A
/// password with stars in it is one.
pub fn hides_a_login(source: &str) -> bool {
    source
        .split(['/', '?', '#', '&', '=', '@', ':'])
        .any(|part| part == "***")
}

/// A camera's address without its login: `rtsp://user:pass@host/x` becomes `rtsp://***@host/x`, and
/// a login among the settings after `?`, or in a part of the path that holds settings, is hidden. An
/// address with nothing to hide is kept, and one whose login cannot be told from its settings is
/// hidden whole. A login that is a plain part of the path cannot be told from the stream's name, and
/// stays.
pub fn redact_source(source: &str) -> String {
    let Some((scheme, rest)) = address_parts(source) else {
        return source.to_string();
    };
    let (login, rest) = match login_ends(rest) {
        // The last `@` may be a setting's own, and what follows it the end of a password.
        Some(at) if rest[..at].contains('=') => return format!("{scheme}***"),
        Some(at) => ("***@", &rest[at + 1..]),
        None => ("", rest),
    };
    let query_at = rest.find(['?', '#']).unwrap_or(rest.len());
    let (path, query) = rest.split_at(query_at);
    let path: Vec<String> = path
        .split('/')
        .map(|part| match part.contains('=') {
            true => part
                .split('&')
                .map(redact_param)
                .collect::<Vec<_>>()
                .join("&"),
            false => part.to_string(),
        })
        .collect();
    let mut shown = format!("{scheme}{login}{}", path.join("/"));
    if let Some(mark) = query.get(..1) {
        let params: Vec<String> = query[1..].split('&').map(redact_param).collect();
        shown.push_str(mark);
        shown.push_str(&params.join("&"));
    }
    shown
}

/// Everything [`redact_source`] hides in `source`, which a tool may repeat in its own words;
/// longest first, so that hiding one leaves no end of another.
pub(crate) fn secrets_in(source: &str) -> Vec<String> {
    let Some((_, rest)) = address_parts(source) else {
        return Vec::new();
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    // Where the login ends to a tool that takes its marks as they stand, and where it was meant to.
    let ends = [authority.rfind('@'), login_ends(rest)];
    let logins = ends.into_iter().flatten().map(|at| &rest[..at]);
    // A shorter one would blank out ordinary words in the message.
    let long_enough = |value: &&str| value.len() >= 3;
    let (path, query) = rest.split_at(rest.find(['?', '#']).unwrap_or(rest.len()));
    // A part of the path that names nothing is shown.
    let in_path = path.split(['/', '&']).filter(|part| part.contains('='));
    let mut secrets: Vec<String> = logins
        .flat_map(|login| {
            let password = login.split_once(':').map(|(_, password)| password);
            [Some(login), password.filter(long_enough)]
        })
        .flatten()
        .chain(
            in_path
                .chain(query.split(['?', '#', '&']))
                .filter(|param| !is_shown(param))
                .map(|param| value_of(param).map_or(param, |(_, value)| value))
                .filter(long_enough),
        )
        .map(str::to_string)
        .collect();
    secrets.retain(|s| !s.is_empty());
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    secrets
}

pub struct VisionSupervisor {
    settings: Arc<dyn SettingsRepository>,
    storage: Arc<dyn CameraStorage>,
    bus: Arc<dyn EventBus>,
    registry: LiveCameraRegistry,
    classifier: Option<Arc<dyn VisionClassifier>>,
    face_recognizer: Option<Arc<FaceRecognitionSlot>>,
    profiles: Option<Arc<dyn ProfileRepository>>,
    snapshots: Option<SnapshotConfig>,
    parcel_judge: Option<Arc<dyn ParcelJudge>>,
    open_source: SourceOpener,
    discover: CameraDiscovery,
    node_of: NodeLookup,
    timing: SupervisorTiming,
    network_grace: Duration,
    frame_timeout: Duration,
    /// The node each camera is being read at, by its id.
    open: Arc<Mutex<HashMap<String, String>>>,
    /// When each device now plugged in was first seen.
    first_seen: Mutex<HashMap<PathBuf, Instant>>,
    /// Whether the last change to the list could not be stored, so that is said once.
    unsaved: AtomicBool,
}

enum RunOutcome {
    Ended(anyhow::Result<()>),
    Changed(CaptureChange),
    Unplugged,
}

/// One camera's hold on a device; no other entry opens the device until it is dropped.
struct Held {
    open: Arc<Mutex<HashMap<String, String>>>,
    camera_id: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        lock(&self.open).remove(&self.camera_id);
    }
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

impl VisionSupervisor {
    /// The cheapest capture path the camera and host allow, V4L2 discovery and the default timing.
    pub fn new(
        settings: Arc<dyn SettingsRepository>,
        storage: Arc<dyn CameraStorage>,
        bus: Arc<dyn EventBus>,
        registry: LiveCameraRegistry,
    ) -> Self {
        Self {
            settings,
            storage,
            bus,
            registry,
            classifier: None,
            face_recognizer: None,
            profiles: None,
            snapshots: None,
            parcel_judge: None,
            open_source: Arc::new(|cfg| Box::pin(crate::capture::open_capture(cfg))),
            discover: Arc::new(crate::discovery::detect_v4l2_cameras),
            node_of: Arc::new(crate::discovery::node_of),
            timing: SupervisorTiming::default(),
            network_grace: NETWORK_GRACE,
            frame_timeout: FRAME_TIMEOUT,
            open: Arc::new(Mutex::new(HashMap::new())),
            first_seen: Mutex::new(HashMap::new()),
            unsaved: AtomicBool::new(false),
        }
    }

    pub fn with_classifier(mut self, classifier: Option<Arc<dyn VisionClassifier>>) -> Self {
        self.classifier = classifier;
        self
    }

    /// The picture model that looks at each parcel candidate before it is announced.
    pub fn with_parcel_judge(mut self, judge: Arc<dyn ParcelJudge>) -> Self {
        self.parcel_judge = Some(judge);
        self
    }

    /// Match faces in person and motion events with whatever the slot holds at the time, so
    /// recognition whose models finish downloading after startup is picked up without a restart.
    pub fn with_face_recognizer(mut self, face: Option<Arc<FaceRecognitionSlot>>) -> Self {
        self.face_recognizer = face;
        self
    }

    pub fn with_profile_repo(mut self, profiles: Arc<dyn ProfileRepository>) -> Self {
        self.profiles = Some(profiles);
        self
    }

    pub fn with_snapshots(mut self, snapshots: SnapshotConfig) -> Self {
        self.snapshots = Some(snapshots);
        self
    }

    pub fn with_source_opener(mut self, open: SourceOpener) -> Self {
        self.open_source = open;
        self
    }

    pub fn with_discovery(mut self, discover: CameraDiscovery) -> Self {
        self.discover = discover;
        self
    }

    /// Where a device address leads, for a test with no devices.
    pub fn with_node_lookup(mut self, node_of: NodeLookup) -> Self {
        self.node_of = node_of;
        self
    }

    /// How long a lost network camera is still offered for viewing.
    pub fn with_network_grace(mut self, grace: Duration) -> Self {
        self.network_grace = grace;
        self
    }

    /// How long an open stream may give no picture before its camera counts as lost.
    pub fn with_frame_timeout(mut self, timeout: Duration) -> Self {
        self.frame_timeout = timeout;
        self
    }

    pub fn with_timing(mut self, timing: SupervisorTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Runs for the life of the process: the main camera here, each extra camera in its own task.
    pub async fn run(self) {
        self.registry
            .set_classifier_available(self.classifier.is_some());
        self.settle_cameras().await;
        let me = Arc::new(self);
        tokio::spawn(me.clone().keep_extras_running());
        me.run_slot(CameraSlot::Main).await;
    }

    /// Brings the list up to date with what is plugged in, and starts a loop for each extra camera
    /// on it that has none; a loop ends itself when its camera leaves the list or vision or consent
    /// goes off.
    async fn keep_extras_running(self: Arc<Self>) {
        let mut running: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        loop {
            running.retain(|_, task| !task.is_finished());
            self.settle_cameras().await;
            if let Ok(settings) = self.settings.get().await {
                self.registry.keep_only(&policy::camera_ids(&settings));
                if settings.cameras_enabled && settings.vision_enabled {
                    let main = policy::camera_id(&settings);
                    for camera in
                        policy::normalize_extra_cameras(&settings.vision_extra_cameras, &main)
                    {
                        if running.contains_key(&camera.id) {
                            continue;
                        }
                        let me = self.clone();
                        let slot = CameraSlot::Extra(camera.id.clone());
                        running.insert(
                            camera.id,
                            tokio::spawn(async move { me.run_slot(slot).await }),
                        );
                    }
                }
            }
            self.wait_for_settings().await;
        }
    }

    /// Adds newly plugged cameras to the settings and gives stored numbers their lasting address,
    /// as [`plugged::settle`] says. True when the settings changed. Looks at no device while
    /// cameras or vision are off.
    async fn settle_cameras(&self) -> bool {
        let _one_at_a_time = self.registry.lock_camera_list().await;
        // `read_settings` says when this fails.
        let Ok(mut settings) = self.settings.get().await else {
            return false;
        };
        if !settings.cameras_enabled || !settings.vision_enabled {
            return false;
        }
        let (changes, keys) = self.look(|look| plugged::settle(&mut settings, look));
        if keys.is_empty() {
            return false;
        }
        for change in &changes {
            if let Change::Added { address, .. } = change {
                self.registry.note_added(address);
            }
        }
        if let Err(e) = self.settings.update_fields(&settings, Some(&keys)).await {
            if !self.unsaved.swap(true, Ordering::Relaxed) {
                tracing::warn!(error = %e, changes = changes.len(), "could not store the cameras that are plugged in; trying again at each look");
            }
            return false;
        }
        self.unsaved.store(false, Ordering::Relaxed);
        for change in &changes {
            match change {
                Change::Added { camera, .. } => {
                    tracing::info!(%camera, "added a newly plugged-in camera");
                }
                Change::FoundMain { camera } => {
                    tracing::info!(%camera, "stored the plugged-in camera as the main one");
                }
                Change::Pinned { camera } => {
                    tracing::info!(%camera, "camera address now follows the camera, not its number");
                }
            }
        }
        if keys.contains(plugged::REMOVED_KEY) {
            tracing::info!(
                remembered = settings.vision_removed_cameras.len(),
                "the plugged-in cameras that are not added by themselves changed"
            );
        }
        self.registry.notify_settings_changed();
        true
    }

    /// What `then` makes of the cameras plugged in now.
    fn look<T>(&self, then: impl FnOnce(&Look<'_>) -> T) -> T {
        let cameras = (self.discover)();
        let open = lock(&self.open).clone();
        let unsettled = self.unsettled(&cameras);
        then(&Look {
            cameras: &cameras,
            node_of: &*self.node_of,
            open: &open,
            unsettled: &unsettled,
        })
    }

    /// The USB devices among `cameras` with no lasting link that were first seen less than a poll
    /// ago: the system makes the links a moment after the device.
    fn unsettled(&self, cameras: &[DiscoveredCamera]) -> HashSet<PathBuf> {
        let mut first_seen = lock(&self.first_seen);
        first_seen.retain(|path, _| cameras.iter().any(|c| c.path == *path));
        cameras
            .iter()
            .filter(|c| {
                let seen = first_seen
                    .entry(c.path.clone())
                    .or_insert_with(Instant::now);
                c.usb && c.lasting_link().is_none() && seen.elapsed() < self.timing.poll
            })
            .map(|c| c.path.clone())
            .collect()
    }

    fn desired_for(&self, settings: &Settings, slot: &CameraSlot) -> DesiredCapture {
        match slot {
            CameraSlot::Main => desired_capture(settings, || self.found_main(settings)),
            CameraSlot::Extra(id) => desired_extra_capture(settings, id),
        }
    }

    /// The camera that stands in for a main one nobody set: the one already open, while it is
    /// there, else the first that no entry has.
    fn found_main(&self, settings: &Settings) -> Option<String> {
        let open = lock(&self.open).get(&policy::camera_id(settings)).cloned();
        open.filter(|node| (self.node_of)(node).is_some())
            .or_else(|| {
                self.look(|look| plugged::first_free(settings, look).map(DiscoveredCamera::node))
            })
    }

    /// [`capture_change`], except that a new address for the device already in use is no change.
    fn change_from(
        &self,
        running: &CaptureSpec,
        desired: &DesiredCapture,
    ) -> Option<CaptureChange> {
        if let DesiredCapture::Capture(next) = desired {
            if next.source != running.source && self.is_same_device(running, &next.source) {
                let renamed = CaptureSpec {
                    source: next.source.clone(),
                    ..running.clone()
                };
                return capture_change(&renamed, desired);
            }
        }
        capture_change(running, desired)
    }

    fn is_same_device(&self, running: &CaptureSpec, source: &str) -> bool {
        if !policy::is_device(&running.source) || !policy::is_device(source) {
            return false;
        }
        let open = lock(&self.open).get(&running.camera_id).cloned();
        let node = open.or_else(|| (self.node_of)(&running.source));
        node.is_some() && node == (self.node_of)(source)
    }

    /// Takes `node` for `camera_id`, waiting a moment for an entry that is letting go of it.
    async fn hold(&self, camera_id: &str, node: &str) -> Option<Held> {
        for _ in 0..POLLS_FOR_A_HELD_DEVICE {
            {
                let mut open = lock(&self.open);
                let taken = open.iter().any(|(id, at)| at == node && id != camera_id);
                if !taken {
                    open.insert(camera_id.to_string(), node.to_string());
                    return Some(Held {
                        open: self.open.clone(),
                        camera_id: camera_id.to_string(),
                    });
                }
            }
            tokio::time::sleep(self.timing.poll).await;
        }
        None
    }

    /// Keeps one camera's pipeline running; returns only for an extra camera that is no longer
    /// wanted.
    async fn run_slot(&self, slot: CameraSlot) {
        let mut outage = Outage::default();
        let mut last: Option<CaptureSpec> = None;
        let mut unplugged = false;

        loop {
            let Some(settings) = self.read_settings().await else {
                self.wait_for_settings().await;
                continue;
            };
            let desired = self.desired_for(&settings, &slot);
            // A change that lands as one try ends and the next begins is seen by neither's watch.
            let missed = last
                .as_ref()
                .and_then(|was| self.change_from(was, &desired));
            if let Some(change) = missed {
                self.log_change(&mut last, change);
            }
            // A number just typed or found gets its lasting address before it is opened.
            if let DesiredCapture::Capture(spec) = &desired {
                if last.is_none()
                    && policy::is_numbered_node(&spec.source)
                    && self.settle_cameras().await
                {
                    continue;
                }
            }
            let spec = match desired {
                DesiredCapture::Capture(spec) => spec,
                idle => {
                    if let CameraSlot::Extra(id) = &slot {
                        tracing::info!(camera = %id, "vision supervisor stopped an extra camera");
                        self.registry.clear_camera(id);
                        if idle != DesiredCapture::NoCamera {
                            self.mark_idle(&idle, id);
                        }
                        return;
                    }
                    self.mark_idle(&idle, &policy::camera_id(&settings));
                    outage = Outage::default();
                    self.wait_for_settings().await;
                    continue;
                }
            };

            // What was lost is no longer what is asked for, so a new wrong address is said too.
            if last.is_none() {
                outage = Outage::default();
                unplugged = false;
            }
            last = Some(spec.clone());

            let node = if policy::is_device(&spec.source) {
                let Some(node) = (self.node_of)(&spec.source) else {
                    if !unplugged {
                        unplugged = true;
                        self.mark_unplugged(&spec, &mut outage);
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(self.timing.poll) => {}
                        change = self.watch_for_change(&spec, &slot) => self.log_change(&mut last, change),
                    }
                    continue;
                };
                Some(node)
            } else {
                None
            };
            let plugged_back = std::mem::take(&mut unplugged);
            if plugged_back {
                outage.begin_waits_again();
            }
            let held = match &node {
                None => None,
                Some(node) => match self.hold(&spec.camera_id, node).await {
                    Some(held) => Some(held),
                    None => {
                        let error = "another camera in the list uses this device";
                        self.lose(&spec, error, &mut outage);
                        self.wait_out(&mut last, &spec, &slot, &mut outage).await;
                        continue;
                    }
                },
            };
            // The device may have been let go of because cameras were just turned off.
            if held.is_some() && !self.is_still_wanted(&spec, &slot).await {
                continue;
            }
            self.mark_starting(&spec, plugged_back);
            let gone_for = outage.is_on().then(|| outage.lasted());
            let opened = tokio::select! {
                opened = (self.open_source)(spec.capture_config(node.as_deref())) => opened,
                change = self.watch_for_change(&spec, &slot) => {
                    self.log_change(&mut last, change);
                    continue;
                }
                _ = self.watch_for_unplug(node.as_deref()) => continue,
                never = self.watch_for_grace(&spec, gone_for, Utc::now()) => match never {},
            };
            let OpenedSource {
                mut source,
                capture,
            } = match opened {
                Ok(opened) => opened,
                Err(e) => {
                    drop(held);
                    self.lose(&spec, &format!("{e:#}"), &mut outage);
                    self.wait_out(&mut last, &spec, &slot, &mut outage).await;
                    continue;
                }
            };

            self.registry
                .update_camera(&spec.camera_id, |s| s.capture = Some(capture));
            if !outage.is_on() {
                tracing::info!(camera = %spec.camera_id, source = %redact_source(&spec.source), fps = spec.fps, capture = capture.as_str(), "vision supervisor started the camera pipeline");
            }
            let started = Utc::now();
            let outcome = tokio::select! {
                ended = run_vision_pipeline(
                    source.as_mut(),
                    self.classifier.clone(),
                    self.face_recognizer.clone(),
                    self.storage.clone(),
                    self.bus.clone(),
                    &self.registry,
                    spec.pipeline_config(
                        self.snapshots.clone(),
                        self.parcel_judge.clone(),
                        self.frame_timeout,
                    ),
                ) => RunOutcome::Ended(ended),
                change = self.watch_for_change(&spec, &slot) => RunOutcome::Changed(change),
                _ = self.watch_for_unplug(node.as_deref()) => RunOutcome::Unplugged,
                never = self.watch_for_grace(&spec, gone_for, started) => match never {},
                never = self.watch_for_return(&spec, started, capture, &mut outage) => match never {},
            };
            // The next open of the same camera would find it still held.
            source.close().await;
            drop(held);
            if !matches!(outcome, RunOutcome::Changed(_)) && self.delivered_since(&spec, started) {
                self.note_return(&spec, capture, &mut outage);
            }
            self.registry
                .update_camera(&spec.camera_id, |s| s.capture = None);

            match outcome {
                RunOutcome::Changed(change) => {
                    self.log_change(&mut last, change);
                    if change.restarts() {
                        self.registry
                            .update_camera(&spec.camera_id, |s| s.restarts += 1);
                    }
                }
                // The next look finds the device gone, or back under another number.
                RunOutcome::Unplugged => {}
                RunOutcome::Ended(ended) => {
                    let error = match ended {
                        Ok(()) => "camera stream ended".to_string(),
                        Err(e) => format!("{e:#}"),
                    };
                    self.lose(&spec, &error, &mut outage);
                    self.wait_out(&mut last, &spec, &slot, &mut outage).await;
                }
            }
        }
    }

    /// Whether the settings stored now ask for `spec`; not when they cannot be read.
    async fn is_still_wanted(&self, spec: &CaptureSpec, slot: &CameraSlot) -> bool {
        let Some(settings) = self.read_settings().await else {
            return false;
        };
        self.change_from(spec, &self.desired_for(&settings, slot))
            .is_none()
    }

    async fn read_settings(&self) -> Option<Settings> {
        if let Some(ref profiles) = self.profiles {
            if let Ok(list) = profiles.list().await {
                let mut known = Vec::with_capacity(list.len());
                for p in list {
                    // While the face models download the slot is empty, so nobody counts as enrolled.
                    let face = self
                        .face_recognizer
                        .as_ref()
                        .and_then(|slot| slot.current().ok());
                    let enrollments = match face {
                        Some(face) => face
                            .list_embeddings(&p.id)
                            .await
                            .map(|v| v.len())
                            .unwrap_or(0),
                        None => 0,
                    };
                    known.push(KnownPerson {
                        profile_id: p.id,
                        display_name: p.display_name,
                        enrollments,
                    });
                }
                self.registry.set_known_people(known);
            }
        }
        match self.settings.get().await {
            Ok(settings) => {
                self.registry.sync_settings(&settings);
                Some(settings)
            }
            Err(e) => {
                tracing::warn!(error = %e, "vision supervisor could not read settings");
                None
            }
        }
    }

    async fn wait_for_settings(&self) {
        tokio::select! {
            _ = tokio::time::sleep(self.timing.poll) => {}
            _ = self.registry.settings_changed() => {}
        }
    }

    /// Returns the first settings change that affects `running`; never returns otherwise.
    async fn watch_for_change(&self, running: &CaptureSpec, slot: &CameraSlot) -> CaptureChange {
        loop {
            self.wait_for_settings().await;
            let Some(settings) = self.read_settings().await else {
                continue;
            };
            let desired = self.desired_for(&settings, slot);
            if let Some(change) = self.change_from(running, &desired) {
                return change;
            }
        }
    }

    /// Returns once nothing is plugged in at `node`; never for a camera that has none.
    async fn watch_for_unplug(&self, node: Option<&str>) {
        let Some(node) = node else {
            return std::future::pending().await;
        };
        while (self.node_of)(node).is_some() {
            tokio::time::sleep(self.timing.poll).await;
        }
    }

    /// Marks a network camera disconnected once it has been gone for the grace, `gone_for` of which
    /// had passed at `since`, unless a picture arrives first. Its tries go on beside this.
    async fn watch_for_grace(
        &self,
        spec: &CaptureSpec,
        gone_for: Option<Duration>,
        since: DateTime<Utc>,
    ) -> Infallible {
        if let Some(gone_for) = gone_for.filter(|_| spec.is_network()) {
            tokio::time::sleep(self.network_grace.saturating_sub(gone_for)).await;
            if !self.delivered_since(spec, since) {
                self.mark_disconnected(spec, None);
            }
        }
        std::future::pending().await
    }

    /// Whether a picture from `spec`'s camera has arrived since `started`.
    fn delivered_since(&self, spec: &CaptureSpec, started: DateTime<Utc>) -> bool {
        self.registry
            .last_frame_at(&spec.camera_id)
            .is_some_and(|at| at >= started)
    }

    /// Ends `outage` once the pipeline begun at `started` has a picture; runs beside it.
    async fn watch_for_return(
        &self,
        spec: &CaptureSpec,
        started: DateTime<Utc>,
        capture: CapturePath,
        outage: &mut Outage,
    ) -> Infallible {
        while !self.delivered_since(spec, started) {
            tokio::time::sleep(self.timing.poll).await;
        }
        self.note_return(spec, capture, outage);
        std::future::pending().await
    }

    /// Ends `outage`, with one line and one restart counted when there was one.
    fn note_return(&self, spec: &CaptureSpec, capture: CapturePath, outage: &mut Outage) {
        if let Some(back) = outage.over() {
            self.registry.update_camera(&spec.camera_id, |s| {
                s.restarts += 1;
                s.capture = Some(capture);
            });
            tracing::info!(camera = %spec.camera_id, capture = capture.as_str(), gone_secs = back.gone_secs, failed_tries = back.failures, "camera is back");
        }
    }

    /// A try that failed or a stream that ended: counted, said when it is news, and shown.
    fn lose(&self, spec: &CaptureSpec, error: &str, outage: &mut Outage) {
        self.log_failure(spec, error, outage);
        if spec.is_network() && outage.lasted() >= self.network_grace {
            self.mark_disconnected(spec, Some(error));
        } else {
            self.registry.update_camera(&spec.camera_id, |s| {
                s.state = VisionState::Reconnecting;
                s.capture = None;
                s.last_error = Some(error.to_string());
            });
        }
    }

    /// Counts a failed try and warns when its reason is new to the outage; a try that fails as
    /// the last one did is no news.
    fn log_failure(&self, spec: &CaptureSpec, error: &str, outage: &mut Outage) {
        let new = outage.failed(error);
        let source = redact_source(&spec.source);
        let retry_in = self.retry_in(outage);
        if new {
            tracing::warn!(camera = %spec.camera_id, %source, %error, "camera lost; trying again until it is back");
        } else {
            tracing::debug!(camera = %spec.camera_id, %source, %error, ?retry_in, "camera still lost");
        }
    }

    fn retry_in(&self, outage: &Outage) -> Duration {
        outage.wait(self.timing.backoff_min, self.timing.backoff_max)
    }

    /// Waits before the next try, cut short by a settings change that affects `spec` and by its
    /// device being unplugged.
    async fn wait_out(
        &self,
        last: &mut Option<CaptureSpec>,
        spec: &CaptureSpec,
        slot: &CameraSlot,
        outage: &mut Outage,
    ) {
        let node = match policy::is_device(&spec.source) {
            // An address that leads nowhere is itself what there is to watch.
            true => (self.node_of)(&spec.source).or_else(|| Some(spec.source.clone())),
            false => None,
        };
        let gone_for = outage.is_on().then(|| outage.lasted());
        tokio::select! {
            _ = tokio::time::sleep(self.retry_in(outage)) => {}
            change = self.watch_for_change(spec, slot) => self.log_change(last, change),
            _ = self.watch_for_unplug(node.as_deref()) => outage.begin_waits_again(),
            never = self.watch_for_grace(spec, gone_for, Utc::now()) => match never {},
        }
    }

    /// Says once why what was `last` asked for stopped, and forgets it.
    fn log_change(&self, last: &mut Option<CaptureSpec>, change: CaptureChange) {
        let Some(spec) = last.take() else {
            return;
        };
        if change.clears_feed() {
            self.registry.clear_camera(&spec.camera_id);
        }
        if change.restarts() {
            tracing::info!(camera = %spec.camera_id, reason = change.reason(), "vision supervisor restarting the camera pipeline");
        } else {
            tracing::info!(camera = %spec.camera_id, reason = change.reason(), "vision supervisor stopped the camera pipeline");
        }
    }

    fn mark_idle(&self, desired: &DesiredCapture, camera_id: &str) {
        let Some(state) = desired.idle_state() else {
            return;
        };
        self.registry.update_camera(camera_id, |s| {
            s.state = state;
            s.source = None;
            s.source_kind = None;
            s.fps = None;
            s.capture = None;
            s.last_error = None;
        });
    }

    /// A lost camera that is being tried again stays lost until it gives a picture, unless it was
    /// just `plugged_back` in.
    fn mark_starting(&self, spec: &CaptureSpec, plugged_back: bool) {
        self.registry.update_camera(&spec.camera_id, |s| {
            let lost = matches!(
                s.state,
                VisionState::Reconnecting | VisionState::Disconnected
            );
            if plugged_back || !lost {
                s.state = VisionState::Starting;
            }
            show_spec(s, spec);
        });
    }

    /// The device is not there. Said once: here, or by the stream it ended a moment before.
    fn mark_unplugged(&self, spec: &CaptureSpec, outage: &mut Outage) {
        if outage.is_on() {
            tracing::info!(camera = %spec.camera_id, "the lost camera is not plugged in; waiting for it");
        } else {
            outage.failed(NOT_PLUGGED_IN);
            tracing::warn!(camera = %spec.camera_id, "camera lost; it is not plugged in, and starts again when it is");
        }
        self.mark_disconnected(spec, Some(NOT_PLUGGED_IN));
    }

    /// Takes a camera out of viewing. Its last picture goes with it, so nothing shows it as now.
    fn mark_disconnected(&self, spec: &CaptureSpec, error: Option<&str>) {
        let mut newly = false;
        self.registry.update_camera(&spec.camera_id, |s| {
            newly = s.state != VisionState::Disconnected;
            s.state = VisionState::Disconnected;
            show_spec(s, spec);
            if let Some(error) = error {
                s.last_error = Some(error.to_string());
            }
        });
        if newly {
            self.registry.clear_camera(&spec.camera_id);
            tracing::info!(camera = %spec.camera_id, "camera is disconnected and not offered for viewing until it is back");
        }
    }
}

/// Puts what `spec` asks for in `status`, with nothing capturing yet.
fn show_spec(status: &mut SupervisorStatus, spec: &CaptureSpec) {
    status.source = Some(redact_source(&spec.source));
    status.source_kind = Some(spec.source_kind);
    status.fps = Some(spec.fps);
    status.capture = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use pond_core::shared::services::in_process_event_bus::InProcessEventBus;
    use pond_core::user_data::domain::vision::{CapturedFrame, Frame};
    use pond_core::user_data::mocks::mock_sensor::MockCameraStorage;
    use pond_core::user_data::mocks::mock_settings::MockSettingsRepository;
    use pond_core::user_data::ports::vision::FrameSource;
    use std::sync::atomic::AtomicUsize;

    use crate::plugged::fakes::{node_among, usb};

    fn enabled() -> Settings {
        Settings {
            vision_enabled: true,
            cameras_enabled: true,
            vision_camera_url: "rtsp://cam.local/stream".into(),
            vision_camera_id: "porch".into(),
            vision_fps: 2,
            vision_motion_threshold: 0.05,
            ..Settings::default()
        }
    }

    fn spec_of(settings: &Settings) -> CaptureSpec {
        match desired_capture(settings, || None) {
            DesiredCapture::Capture(spec) => spec,
            other => panic!("expected a capture, got {other:?}"),
        }
    }

    #[test]
    fn consent_off_wins_over_everything_and_never_runs_discovery() {
        let settings = Settings {
            cameras_enabled: false,
            ..enabled()
        };
        let desired = desired_capture(&settings, || panic!("discovery must not run"));
        assert_eq!(desired, DesiredCapture::ConsentOff);

        let settings = Settings {
            vision_enabled: false,
            ..enabled()
        };
        assert_eq!(
            desired_capture(&settings, || None),
            DesiredCapture::VisionOff
        );
    }

    #[test]
    fn a_configured_url_beats_discovery_and_an_empty_one_falls_back_to_it() {
        let configured = spec_of(&enabled());
        assert_eq!(configured.source, "rtsp://cam.local/stream");
        assert_eq!(configured.source_kind, SourceKind::Configured);

        let blank = Settings {
            vision_camera_url: "  ".into(),
            ..enabled()
        };
        assert_eq!(desired_capture(&blank, || None), DesiredCapture::NoCamera);
        match desired_capture(&blank, || Some("/dev/video0".into())) {
            DesiredCapture::Capture(spec) => {
                assert_eq!(spec.source, "/dev/video0");
                assert_eq!(spec.source_kind, SourceKind::Discovered);
            }
            other => panic!("expected the discovered camera, got {other:?}"),
        }
    }

    #[test]
    fn the_spec_carries_clamped_values() {
        let spec = spec_of(&Settings {
            vision_fps: 60,
            vision_motion_threshold: 0.9,
            vision_camera_id: " ".into(),
            ..enabled()
        });
        assert_eq!(spec.fps, 30);
        assert_eq!(spec.motion_threshold, 0.5);
        assert_eq!(spec.camera_id, policy::DEFAULT_CAMERA_ID);
    }

    #[test]
    fn each_capture_setting_change_restarts_and_nothing_else_does() {
        let base = enabled();
        let running = spec_of(&base);

        let unchanged = Settings {
            vision_event_cooldown_secs: 99,
            vision_event_types: vec!["person".into()],
            vision_face_recognition_enabled: false,
            ..base.clone()
        };
        assert_eq!(
            capture_change(&running, &desired_capture(&unchanged, || None)),
            None,
            "bus settings apply live without a restart"
        );

        let cases: [(Settings, CaptureChange); 4] = [
            (
                Settings {
                    vision_camera_url: "rtsp://other/stream".into(),
                    ..base.clone()
                },
                CaptureChange::SourceChanged,
            ),
            (
                Settings {
                    vision_camera_id: "garage".into(),
                    ..base.clone()
                },
                CaptureChange::CameraIdChanged,
            ),
            (
                Settings {
                    vision_fps: 4,
                    ..base.clone()
                },
                CaptureChange::FpsChanged,
            ),
            (
                Settings {
                    vision_motion_threshold: 0.2,
                    ..base.clone()
                },
                CaptureChange::MotionThresholdChanged,
            ),
        ];
        for (settings, want) in cases {
            let got = capture_change(&running, &desired_capture(&settings, || None));
            assert_eq!(got, Some(want));
            assert!(want.restarts(), "{want:?} keeps capturing");
        }

        // A value that clamps to the running one is not a change.
        let clamped_same = Settings {
            vision_fps: 2,
            vision_motion_threshold: 0.05,
            ..base.clone()
        };
        assert_eq!(
            capture_change(&running, &desired_capture(&clamped_same, || None)),
            None
        );
    }

    #[test]
    fn turning_vision_or_consent_off_stops_rather_than_restarts() {
        let running = spec_of(&enabled());
        for (desired, want) in [
            (DesiredCapture::ConsentOff, CaptureChange::ConsentRevoked),
            (DesiredCapture::VisionOff, CaptureChange::VisionDisabled),
            (DesiredCapture::NoCamera, CaptureChange::CameraGone),
        ] {
            let got = capture_change(&running, &desired).expect("must stop");
            assert_eq!(got, want);
            assert!(!got.restarts());
        }
    }

    #[test]
    fn credentials_never_reach_the_status() {
        assert_eq!(
            redact_source("rtsp://admin:hunter2@192.168.1.20:554/live?ch=1"),
            "rtsp://***@192.168.1.20:554/live?ch=1"
        );
        assert_eq!(
            redact_source("http://user@cam.local/mjpeg"),
            "http://***@cam.local/mjpeg"
        );
        assert_eq!(
            redact_source("rtsp://cam.local/a@b"),
            "rtsp://cam.local/a@b",
            "an @ in the path is not a credential"
        );
        assert_eq!(redact_source("/dev/video0"), "/dev/video0");
        for (address, shown) in [
            // Marks a login should have escaped.
            ("rtsp://ann:a/b?c#d@cam/live", "rtsp://***@cam/live"),
            ("rtsp://ann:a@b/c@cam/live", "rtsp://***@cam/live"),
            // Logins carried as settings.
            (
                "http://cam:80/video.cgi?usr=amina&pwd=duck&channel=2",
                "http://cam:80/video.cgi?usr=***&pwd=***&channel=2",
            ),
            ("http://cam/snap?duck", "http://cam/snap?***"),
            (
                "rtsp://cam:554/user=amina&password=duck&channel=1&stream=0.sdp",
                "rtsp://cam:554/user=***&password=***&channel=1&stream=0.sdp",
            ),
            (
                "rtsp://cam/user=amina_password=duck_channel=1",
                "rtsp://cam/user=***",
            ),
            ("rtsp://cam:554/h264/ch1", "rtsp://cam:554/h264/ch1"),
            // An @ that ends no login.
            ("rtsp://[fe80::1]/live@1", "rtsp://[fe80::1]/live@1"),
            // A port, or a password that starts with digits.
            ("rtsp://cam:554/live@1", "rtsp://***@1"),
            ("rtsp://ann:123/duck@cam/live", "rtsp://***@cam/live"),
            ("rtsp://ann/b:duck@cam/live", "rtsp://***@cam/live"),
            ("rtsp://ann:123#duck@cam/live", "rtsp://***@cam/live"),
            // Too few slashes, too many, and no scheme before them.
            ("rtsp:/ann:duck@cam/live", "rtsp:/***@cam/live"),
            ("rtsp:///ann:duck@cam/live", "rtsp:///***@cam/live"),
            ("//ann:duck@cam/live", "//***@cam/live"),
            (
                "cam/live?pwd=duck&from=rtsp://x",
                "cam/live?pwd=***&from=***",
            ),
            // A login in base64.
            ("http://cam/snap?YW5uOmR1Y2s=", "http://cam/snap?***"),
            (
                "http://cam:80/video.cgi?usr=ann&pwd=duck@pond",
                "http://***",
            ),
            ("rtsp://ann:duck@cam/x?password=duck@pond", "rtsp://***"),
            // A setting that is shown, with a login joined to it.
            (
                "rtsp://cam/channel=1_password=duck",
                "rtsp://cam/channel=***",
            ),
            (
                "http://cam/v?channel=1;pwd=duck",
                "http://cam/v?channel=***",
            ),
            ("http://cam/v?ch=1#pwd=duck", "http://cam/v?ch=***"),
            // Typed without its scheme.
            ("ann:duck@cam:554/live", "***@cam:554/live"),
        ] {
            assert_eq!(redact_source(address), shown);
            assert_eq!(hides_a_login(shown), address != shown, "{shown}");
            for secret in secrets_in(address) {
                assert!(!shown.contains(&secret), "{secret} in {shown}");
            }
        }
    }

    /// A source that yields a frame every few milliseconds until dropped.
    struct EndlessSource;

    #[async_trait]
    impl FrameSource for EndlessSource {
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

    fn open_as(source: impl FrameSource + 'static, capture: CapturePath) -> OpenFuture {
        let source: Box<dyn FrameSource> = Box::new(source);
        Box::pin(async move { Ok(OpenedSource { source, capture }) })
    }

    fn fast() -> SupervisorTiming {
        SupervisorTiming {
            poll: Duration::from_millis(20),
            backoff_min: Duration::from_millis(20),
            backoff_max: Duration::from_millis(40),
        }
    }

    async fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    fn with_gate(settings: Settings, url: &str) -> Settings {
        Settings {
            vision_extra_cameras: vec![policy::CameraSource {
                id: "gate".into(),
                url: url.into(),
                audio_url: String::new(),
                listen_for_deliveries: false,
            }],
            ..settings
        }
    }

    #[test]
    fn an_extra_camera_obeys_consent_and_goes_when_it_leaves_the_list() {
        match desired_extra_capture(&with_gate(enabled(), "/dev/video2"), "gate") {
            DesiredCapture::Capture(spec) => {
                assert_eq!(spec.camera_id, "gate");
                assert_eq!(spec.source, "/dev/video2");
                assert_eq!(spec.source_kind, SourceKind::Configured);
            }
            other => panic!("expected a capture, got {other:?}"),
        }
        let off = Settings {
            cameras_enabled: false,
            ..with_gate(enabled(), "/dev/video2")
        };
        assert_eq!(
            desired_extra_capture(&off, "gate"),
            DesiredCapture::ConsentOff
        );
        assert_eq!(
            desired_extra_capture(&enabled(), "gate"),
            DesiredCapture::NoCamera
        );
    }

    #[tokio::test]
    async fn extra_cameras_run_beside_the_main_one_and_stop_when_removed() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings
            .update(&with_gate(enabled(), "/dev/video2"))
            .await
            .unwrap();
        let registry = LiveCameraRegistry::new();
        let sources = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = sources.clone();
        let supervisor = VisionSupervisor::new(
            settings.clone(),
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_discovery(Arc::new(Vec::new))
        .with_node_lookup(Arc::new(|node: &str| Some(node.to_string())))
        .with_source_opener(Arc::new(move |cfg| {
            seen.lock().unwrap().push(cfg.input.clone());
            open_as(EndlessSource, CapturePath::Software)
        }));
        let task = tokio::spawn(supervisor.run());

        wait_until("both live", || {
            registry.is_live("porch") && registry.is_live("gate")
        })
        .await;
        assert_eq!(
            registry.status().camera_id.as_deref(),
            Some("porch"),
            "the main camera keeps the status"
        );

        settings.update(&enabled()).await.unwrap();
        wait_until("gate gone", || !registry.is_live("gate")).await;
        assert!(registry.is_live("porch"));
        assert!(sources.lock().unwrap().contains(&"/dev/video2".to_string()));

        // Back on the list, it starts again.
        settings
            .update(&with_gate(enabled(), "/dev/video2"))
            .await
            .unwrap();
        wait_until("gate back", || registry.is_live("gate")).await;
        task.abort();
    }

    #[tokio::test]
    async fn the_supervisor_follows_settings_live() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let opened = Arc::new(AtomicUsize::new(0));
        let opens = opened.clone();
        let supervisor = VisionSupervisor::new(
            settings.clone(),
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_discovery(Arc::new(Vec::new))
        .with_source_opener(Arc::new(move |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            open_as(EndlessSource, CapturePath::Hardware)
        }));
        let task = tokio::spawn(supervisor.run());

        wait_until("running", || {
            registry.status().state == VisionState::Running
        })
        .await;
        assert!(registry.is_live("porch"));
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(registry.status().capture, Some(CapturePath::Hardware));

        // A capture setting change restarts the pipeline with the new value.
        settings
            .update(&Settings {
                vision_fps: 4,
                ..enabled()
            })
            .await
            .unwrap();
        wait_until("restart", || opened.load(Ordering::SeqCst) == 2).await;
        wait_until("running at 4 fps", || {
            let s = registry.status();
            s.state == VisionState::Running && s.fps == Some(4)
        })
        .await;
        assert_eq!(registry.status().restarts, 1);

        // Revoking consent stops capture and drops the cached frame.
        settings
            .update(&Settings {
                cameras_enabled: false,
                vision_fps: 4,
                ..enabled()
            })
            .await
            .unwrap();
        wait_until("consent off", || {
            registry.status().state == VisionState::ConsentOff
        })
        .await;
        assert!(registry.get_latest_frame("porch").is_none());
        assert_eq!(registry.status().capture, None, "nothing is capturing");
        let opens_when_revoked = opened.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            opened.load(Ordering::SeqCst),
            opens_when_revoked,
            "no capture is attempted while consent is off"
        );
        assert!(registry.get_latest_frame("porch").is_none());

        // Vision off reads as off once consent is back.
        settings
            .update(&Settings {
                vision_enabled: false,
                ..enabled()
            })
            .await
            .unwrap();
        wait_until("off", || registry.status().state == VisionState::Off).await;
        task.abort();
    }

    #[tokio::test]
    async fn a_dying_stream_is_reconnected_and_its_error_shown_until_frames_return() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let tries = attempts.clone();
        let supervisor = VisionSupervisor::new(
            settings,
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_source_opener(Arc::new(move |_| {
            if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                return Box::pin(async { Err(anyhow::anyhow!("connection refused")) });
            }
            open_as(EndlessSource, CapturePath::Software)
        }));
        let task = tokio::spawn(supervisor.run());

        wait_until("the failure is visible", || {
            registry
                .status()
                .last_error
                .is_some_and(|e| e.contains("connection refused"))
        })
        .await;
        wait_until("recovered", || {
            registry.status().state == VisionState::Running
        })
        .await;
        assert_eq!(registry.status().last_error, None);
        task.abort();
    }

    #[tokio::test]
    async fn a_settings_save_wakes_the_supervisor_before_its_poll() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let supervisor = VisionSupervisor::new(
            settings.clone(),
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(SupervisorTiming {
            poll: Duration::from_secs(3600),
            ..fast()
        })
        .with_source_opener(Arc::new(|_| open_as(EndlessSource, CapturePath::Software)));
        let task = tokio::spawn(supervisor.run());
        wait_until("running", || {
            registry.status().state == VisionState::Running
        })
        .await;

        settings
            .update(&Settings {
                vision_enabled: false,
                ..enabled()
            })
            .await
            .unwrap();
        registry.notify_settings_changed();
        wait_until("stopped on notify", || {
            registry.status().state == VisionState::Off
        })
        .await;
        task.abort();
    }

    /// The USB cameras plugged into a made-up computer.
    #[derive(Clone, Default)]
    struct Ports(Arc<std::sync::Mutex<Vec<DiscoveredCamera>>>);

    impl Ports {
        fn plug(&self, node: u32, serial: &str) {
            self.0.lock().unwrap().push(usb(node, serial, serial));
        }

        fn unplug_all(&self) {
            self.0.lock().unwrap().clear();
        }
    }

    /// A supervisor over `ports` that notes each address it opens in the list it is given back with.
    fn plugged_into(
        ports: &Ports,
        settings: Arc<MockSettingsRepository>,
        registry: &LiveCameraRegistry,
    ) -> (VisionSupervisor, Arc<std::sync::Mutex<Vec<String>>>) {
        let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (listed, looked_up, opens) = (ports.clone(), ports.clone(), opened.clone());
        let supervisor = VisionSupervisor::new(
            settings,
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_discovery(Arc::new(move || listed.0.lock().unwrap().clone()))
        .with_node_lookup(Arc::new(move |source: &str| {
            node_among(&looked_up.0.lock().unwrap(), source)
        }))
        .with_source_opener(Arc::new(move |cfg| {
            opens.lock().unwrap().push(cfg.input.clone());
            open_as(EndlessSource, CapturePath::Software)
        }));
        (supervisor, opened)
    }

    fn state_of(registry: &LiveCameraRegistry, id: &str) -> Option<VisionState> {
        registry.camera_status(id).map(|s| s.state)
    }

    const PORCH: &str = "/dev/v4l/by-id/usb-porch-video-index0";

    #[tokio::test]
    async fn an_unplugged_camera_is_disconnected_and_starts_again_when_it_is_back() {
        let ports = Ports::default();
        ports.plug(0, "porch");
        let settings = Arc::new(MockSettingsRepository::new());
        settings
            .update(&Settings {
                vision_camera_url: PORCH.into(),
                ..enabled()
            })
            .await
            .unwrap();
        let registry = LiveCameraRegistry::new();
        let (supervisor, opened) = plugged_into(&ports, settings.clone(), &registry);
        let task = tokio::spawn(supervisor.run());
        wait_until("live", || registry.is_live("porch")).await;

        ports.unplug_all();
        wait_until("disconnected", || {
            state_of(&registry, "porch") == Some(VisionState::Disconnected)
        })
        .await;
        assert!(registry.get_latest_frame("porch").is_none());
        assert!(registry.last_frame_at("porch").is_some());
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(opened.lock().unwrap().len(), 1, "nothing there to open");
        assert_eq!(registry.status().restarts, 0, "waiting is not restarting");
        assert_eq!(
            settings.get().await.unwrap().vision_camera_url,
            PORCH,
            "it keeps its place"
        );

        // Back in another port, under another number.
        ports.plug(3, "porch");
        wait_until("live again", || registry.is_live("porch")).await;
        wait_until("counted", || registry.status().restarts == 1).await;
        assert_eq!(*opened.lock().unwrap(), ["/dev/video0", "/dev/video3"]);
        task.abort();
    }

    #[tokio::test]
    async fn a_newly_plugged_camera_is_stored_once_and_starts_by_itself() {
        let ports = Ports::default();
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let (supervisor, _) = plugged_into(&ports, settings.clone(), &registry);
        let task = tokio::spawn(supervisor.run());
        wait_until("main live", || registry.is_live("porch")).await;

        ports.plug(2, "yard");
        wait_until("the new camera is live", || registry.is_live("yard")).await;
        ports.unplug_all();
        wait_until("it is unplugged", || {
            state_of(&registry, "yard") == Some(VisionState::Disconnected)
        })
        .await;
        assert_eq!(state_of(&registry, "porch"), Some(VisionState::Running));
        ports.plug(5, "yard");
        wait_until("it is back", || registry.is_live("yard")).await;
        assert_eq!(
            settings.get().await.unwrap().vision_extra_cameras.len(),
            1,
            "one camera, one entry"
        );
        assert_eq!(registry.status().restarts, 0, "the main camera never did");
        task.abort();
    }

    #[tokio::test]
    async fn a_camera_added_by_itself_never_undoes_a_save_made_at_the_same_moment() {
        let ports = Ports::default();
        ports.plug(2, "yard");
        let settings = Arc::new(MockSettingsRepository::new());
        settings
            .update(&with_gate(enabled(), "rtsp://old"))
            .await
            .unwrap();
        let registry = LiveCameraRegistry::new();
        let (supervisor, _) = plugged_into(&ports, settings.clone(), &registry);

        let saving = registry.lock_camera_list().await;
        let settling = supervisor.settle_cameras();
        tokio::pin!(settling);
        let early = tokio::time::timeout(Duration::from_millis(50), &mut settling).await;
        assert!(early.is_err(), "it waits for the save");
        settings
            .update(&with_gate(enabled(), "rtsp://new"))
            .await
            .unwrap();
        drop(saving);
        assert!(settling.await);

        let stored = settings.get().await.unwrap().vision_extra_cameras;
        let urls: Vec<&str> = stored.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(urls, ["rtsp://new", "/dev/v4l/by-id/usb-yard-video-index0"]);
    }

    #[tokio::test]
    async fn a_camera_that_waited_for_its_device_is_not_opened_once_consent_is_gone() {
        let ports = Ports::default();
        ports.plug(0, "yard");
        let settings = Arc::new(MockSettingsRepository::new());
        let listed = with_gate(enabled(), "/dev/v4l/by-id/usb-yard-video-index0");
        settings.update(&listed).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let (supervisor, opened) = plugged_into(&ports, settings.clone(), &registry);
        let supervisor = supervisor.with_timing(SupervisorTiming {
            poll: Duration::from_millis(200),
            ..fast()
        });
        // Another entry has the device.
        lock(&supervisor.open).insert("porch".into(), "/dev/video0".into());

        let revoke = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            settings
                .update(&Settings {
                    cameras_enabled: false,
                    ..listed
                })
                .await
                .unwrap();
            lock(&supervisor.open).remove("porch");
        };
        let slot = supervisor.run_slot(CameraSlot::Extra("gate".into()));
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(slot, revoke) })
            .await
            .expect("the camera's loop ends");
        assert!(opened.lock().unwrap().is_empty());
        assert_eq!(state_of(&registry, "gate"), Some(VisionState::ConsentOff));
    }

    #[tokio::test]
    async fn a_stored_number_is_replaced_without_opening_the_camera_twice() {
        let ports = Ports::default();
        ports.plug(0, "porch");
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let (supervisor, opened) = plugged_into(&ports, settings.clone(), &registry);
        settings
            .update(&Settings {
                vision_camera_url: "/dev/video0".into(),
                ..enabled()
            })
            .await
            .unwrap();
        let task = tokio::spawn(supervisor.run());
        wait_until("live", || registry.is_live("porch")).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(settings.get().await.unwrap().vision_camera_url, PORCH);
        assert_eq!(*opened.lock().unwrap(), ["/dev/video0"]);
        assert_eq!(registry.status().restarts, 0);
        task.abort();
    }

    #[tokio::test]
    async fn no_device_is_looked_at_while_cameras_are_off() {
        for off in [
            Settings {
                cameras_enabled: false,
                ..enabled()
            },
            Settings {
                vision_enabled: false,
                ..enabled()
            },
        ] {
            let settings = Arc::new(MockSettingsRepository::new());
            settings.update(&off).await.unwrap();
            let supervisor = VisionSupervisor::new(
                settings,
                Arc::new(MockCameraStorage::new()),
                Arc::new(InProcessEventBus::new()),
                LiveCameraRegistry::new(),
            )
            .with_discovery(Arc::new(|| -> Vec<DiscoveredCamera> {
                panic!("no look without consent")
            }));
            assert!(!supervisor.settle_cameras().await);
        }
    }

    #[tokio::test]
    async fn a_network_camera_leaves_viewing_after_its_grace_and_failed_tries_are_no_restarts() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let tries = Arc::new(AtomicUsize::new(0));
        let back = Arc::new(AtomicBool::new(false));
        let (counted, is_back) = (tries.clone(), back.clone());
        let supervisor = VisionSupervisor::new(
            settings,
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(SupervisorTiming {
            poll: Duration::from_millis(5),
            backoff_min: Duration::from_millis(1),
            backoff_max: Duration::from_millis(2),
        })
        .with_network_grace(Duration::from_millis(300))
        .with_discovery(Arc::new(Vec::new))
        .with_source_opener(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            match is_back.load(Ordering::SeqCst) {
                true => open_as(EndlessSource, CapturePath::Software),
                false => Box::pin(async { Err(anyhow::anyhow!("no route to host")) }),
            }
        }));
        let task = tokio::spawn(supervisor.run());
        wait_until("lost", || {
            state_of(&registry, "porch") == Some(VisionState::Reconnecting)
        })
        .await;
        wait_until("past its grace", || {
            state_of(&registry, "porch") == Some(VisionState::Disconnected)
        })
        .await;
        wait_until("still tried", || tries.load(Ordering::SeqCst) >= 50).await;
        assert_eq!(registry.status().restarts, 0);
        assert_eq!(
            state_of(&registry, "porch"),
            Some(VisionState::Disconnected),
            "a try does not offer it again"
        );

        back.store(true, Ordering::SeqCst);
        wait_until("back", || {
            state_of(&registry, "porch") == Some(VisionState::Running)
        })
        .await;
        wait_until("one restart", || registry.status().restarts == 1).await;
        task.abort();
    }

    /// A connection that stays open and says nothing.
    struct SilentSource;

    #[async_trait]
    impl FrameSource for SilentSource {
        async fn next_frame(&mut self) -> anyhow::Result<Option<CapturedFrame>> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_stream_that_goes_silent_is_lost() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let supervisor = VisionSupervisor::new(
            settings,
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_discovery(Arc::new(Vec::new))
        .with_frame_timeout(Duration::from_millis(50))
        .with_source_opener(Arc::new(|_| open_as(SilentSource, CapturePath::Software)));
        let task = tokio::spawn(supervisor.run());
        wait_until("lost", || {
            registry
                .status()
                .last_error
                .is_some_and(|e| e.contains("no picture for"))
        })
        .await;
        task.abort();
    }

    /// A camera only one capture can hold, released a moment after its capture is closed.
    struct ExclusiveSource(Arc<AtomicBool>);

    #[async_trait]
    impl FrameSource for ExclusiveSource {
        async fn next_frame(&mut self) -> anyhow::Result<Option<CapturedFrame>> {
            EndlessSource.next_frame().await
        }

        async fn close(&mut self) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.0.store(false, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn a_capture_setting_change_waits_for_the_old_capture_to_let_go() {
        let settings = Arc::new(MockSettingsRepository::new());
        settings.update(&enabled()).await.unwrap();
        let registry = LiveCameraRegistry::new();
        let held = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicUsize::new(0));
        let (camera, refused) = (held.clone(), busy.clone());
        let supervisor = VisionSupervisor::new(
            settings.clone(),
            Arc::new(MockCameraStorage::new()),
            Arc::new(InProcessEventBus::new()),
            registry.clone(),
        )
        .with_timing(fast())
        .with_source_opener(Arc::new(move |_| {
            if camera.swap(true, Ordering::SeqCst) {
                refused.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { Err(anyhow::anyhow!("device busy")) });
            }
            open_as(ExclusiveSource(camera.clone()), CapturePath::CameraJpeg)
        }));
        let task = tokio::spawn(supervisor.run());
        wait_until("running", || {
            registry.status().state == VisionState::Running
        })
        .await;

        settings
            .update(&Settings {
                vision_fps: 24,
                ..enabled()
            })
            .await
            .unwrap();
        wait_until("running at 24 fps", || {
            let s = registry.status();
            s.state == VisionState::Running && s.fps == Some(24)
        })
        .await;
        let status = registry.status();
        assert_eq!(busy.load(Ordering::SeqCst), 0, "never opened while held");
        assert_eq!(status.restarts, 1, "one deliberate restart, no reconnect");
        assert_eq!(status.last_error, None);
        assert_eq!(status.capture, Some(CapturePath::CameraJpeg));
        task.abort();
    }
}
