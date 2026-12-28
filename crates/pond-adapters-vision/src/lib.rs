//! Vision events (ffmpeg capture, motion differencing, optional local labelling) feed the same
//! `camera_events` store and EventBus as the external camera-event API.

pub mod annotate;
mod camera_list;
mod capture;
mod close_up;
mod discovery;
mod doorstep_ear;
mod ffmpeg_source;
mod gst;
mod jpeg_decode;
mod jpeg_stream;
mod live_feed;
mod motion;
mod outage;
mod parcel;
mod pipeline;
mod plugged;
mod process;
mod scene;
mod snapshot;
mod supervisor;
mod tracker;

pub use annotate::{
    annotate_frame, annotate_jpeg, annotate_jpeg_for_model, compress_frame_for_model,
    format_known_people, FrameAnnotation, KnownPerson, MODEL_IMAGE_MAX_DIM, MODEL_JPEG_QUALITY,
};
pub use camera_list::{camera_views, reported_state, CameraView};
pub use capture::{open_capture, OpenFuture, OpenedSource, FIRST_FRAME_TIMEOUT};
pub use discovery::{detect_v4l2_cameras, CameraConnection, DiscoveredCamera};
pub use doorstep_ear::{ear_status, DetectorFactory, DoorstepEar, EarParts, EarStatus};
pub use ffmpeg_source::{CaptureConfig, FfmpegFrameSource};
pub use live_feed::{
    CapturePath, LiveCameraRegistry, SourceKind, SupervisorStatus, VisionBusConfig, VisionState,
    LIVE_FRAME_WINDOW,
};
pub use motion::{min_reference_age, MotionConfig, MotionDetector, MOTION_SPAN};
pub use pipeline::{run_vision_pipeline, VisionPipelineConfig, FRAME_TIMEOUT};
pub use plugged::remember_removed_names;
pub use snapshot::{frame_to_jpeg_bytes, write_snapshot, write_snapshot_jpeg, SnapshotConfig};
pub use supervisor::{
    capture_change, desired_capture, hides_a_login, redact_source, CameraDiscovery, CaptureChange,
    CaptureSpec, DesiredCapture, NodeLookup, SourceOpener, SupervisorTiming, VisionSupervisor,
    NETWORK_GRACE, RECONNECT_BACKOFF_MAX, RECONNECT_BACKOFF_MIN, SETTINGS_POLL_INTERVAL,
};
