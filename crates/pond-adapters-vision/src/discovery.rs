//! Automatic discovery of local video capture devices (USB webcams, V4L2 nodes), and the lasting
//! address each one has. `/dev/videoN` is given out afresh whenever a camera is plugged in, so it
//! says where a camera is now and never which camera it is.

use std::path::{Path, PathBuf};

use pond_core::user_data::domain::vision::is_device;

const SYSFS: &str = "/sys/class/video4linux";
const BY_ID: &str = "/dev/v4l/by-id";
const BY_PATH: &str = "/dev/v4l/by-path";

/// A local video device discovered via sysfs / V4L2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredCamera {
    /// Device node path, e.g. `/dev/video0`.
    pub path: PathBuf,
    /// Friendly device name, e.g. `"HD Pro Webcam C920"`.
    pub name: String,
    /// Device index from sysfs (primary video capture is index 0).
    pub index: u32,
    /// Whether it is plugged in over USB; a board's own sensor and a virtual device are not.
    pub usb: bool,
    /// Its link named after its make, model and serial number.
    pub by_id: Option<PathBuf>,
    /// Its link named after the port it is plugged into.
    pub by_path: Option<PathBuf>,
    /// Another plugged-in camera of the same make has the same `by_id` name, which then leads to
    /// only one of them.
    pub id_shared: bool,
}

impl DiscoveredCamera {
    /// The address that keeps naming this camera when its number changes: by identity, else by
    /// port. `None` when it has neither, and for a camera that is not on USB.
    pub fn lasting_link(&self) -> Option<&Path> {
        if !self.usb {
            return None;
        }
        self.by_id
            .as_deref()
            .filter(|_| !self.id_shared)
            .or(self.by_path.as_deref())
    }

    /// The address to store for this camera: its lasting link, else its node.
    pub fn address(&self) -> String {
        self.lasting_link()
            .unwrap_or(&self.path)
            .to_string_lossy()
            .into_owned()
    }

    /// The node it answers at now.
    pub fn node(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

/// How a camera's pictures reach the pond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraConnection {
    Usb,
    Network,
    /// A sensor on the board's own camera connector.
    Csi,
    /// A file or a virtual device.
    Other,
}

impl CameraConnection {
    /// The word `GET /vision/status` uses.
    pub fn as_str(&self) -> &'static str {
        match self {
            CameraConnection::Usb => "usb",
            CameraConnection::Network => "network",
            CameraConnection::Csi => "csi",
            CameraConnection::Other => "other",
        }
    }

    /// The connection of the camera at `source`. A device that is not there now is taken for a USB
    /// one, the only kind that comes and goes.
    pub fn of(source: &str) -> Self {
        connection_in(Path::new(SYSFS), source)
    }
}

fn connection_in(sysfs: &Path, source: &str) -> CameraConnection {
    if !is_device(source) {
        let network = source.contains("://") && !source.starts_with("file://");
        return match network {
            true => CameraConnection::Network,
            false => CameraConnection::Other,
        };
    }
    let place = Path::new(source)
        .file_name()
        .filter(|_| !source.starts_with("/dev/v4l/"))
        .and_then(|node| std::fs::canonicalize(sysfs.join(node)).ok());
    match place {
        None => CameraConnection::Usb,
        Some(place) if on_usb(&place) => CameraConnection::Usb,
        Some(place) if place.components().any(|c| c.as_os_str() == "virtual") => {
            CameraConnection::Other
        }
        Some(_) => CameraConnection::Csi,
    }
}

/// The node a device address leads to now, or `None` when nothing is plugged in there.
pub fn node_of(source: &str) -> Option<String> {
    std::fs::canonicalize(source)
        .ok()
        .map(|node| node.to_string_lossy().into_owned())
}

/// Scan `/sys/class/video4linux/` for local video devices.
pub fn detect_v4l2_cameras() -> Vec<DiscoveredCamera> {
    let mut cameras = scan_v4l2(Path::new(SYSFS), Path::new(BY_ID), Path::new(BY_PATH));
    cameras.retain(|c| c.path.exists());
    cameras
}

/// Whether a device's place in sysfs is below a USB bus (`.../usb1/1-2/1-2:1.0/...`).
fn on_usb(place: &Path) -> bool {
    place.components().any(|c| {
        c.as_os_str()
            .to_str()
            .and_then(|part| part.strip_prefix("usb"))
            .is_some_and(|bus| !bus.is_empty() && bus.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Each link in `dir` with the name of the node it leads to, in the order of their names.
fn links_in(dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut links: Vec<(PathBuf, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let to = std::fs::read_link(entry.path()).ok()?;
            let node = to.file_name()?.to_string_lossy().into_owned();
            Some((entry.path(), node))
        })
        .collect();
    links.sort();
    links
}

fn scan_v4l2(sysfs: &Path, by_id: &Path, by_path: &Path) -> Vec<DiscoveredCamera> {
    let Ok(entries) = std::fs::read_dir(sysfs) else {
        return Vec::new();
    };
    let (ids, ports) = (links_in(by_id), links_in(by_path));
    let link_to = |links: &[(PathBuf, String)], node: &str| {
        links
            .iter()
            .find(|(_, to)| to == node)
            .map(|(link, _)| link.clone())
    };

    let mut cameras = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if !name_str.starts_with("video") {
            continue;
        }

        let dev_path = PathBuf::from("/dev").join(&*name_str);
        let name = std::fs::read_to_string(entry.path().join("name"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| name_str.to_string());

        let index = std::fs::read_to_string(entry.path().join("index"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);

        cameras.push(DiscoveredCamera {
            path: dev_path,
            name,
            index,
            usb: std::fs::canonicalize(entry.path()).is_ok_and(|place| on_usb(&place)),
            by_id: link_to(&ids, &name_str),
            by_path: link_to(&ports, &name_str),
            id_shared: false,
        });
    }

    // Two cameras whose identity links have one name leave one of them without a link. Its port
    // link is there, so the system is done with it and no link is still to come.
    let without_id: Vec<(String, u32)> = cameras
        .iter()
        .filter(|c| c.usb && c.by_id.is_none() && c.by_path.is_some())
        .map(|c| (c.name.clone(), c.index))
        .collect();
    for camera in &mut cameras {
        camera.id_shared = camera.by_id.is_some()
            && without_id
                .iter()
                .any(|(name, index)| *name == camera.name && *index == camera.index);
    }

    cameras.sort_by(|a, b| a.path.cmp(&b.path));
    cameras
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn scan_v4l2_sysfs_discovers_cameras_and_parses_index() {
        let tmp = tempdir().unwrap();
        let sysfs = tmp.path();

        let v0 = sysfs.join("video0");
        std::fs::create_dir_all(&v0).unwrap();
        std::fs::write(v0.join("name"), "HD Pro Webcam C920\n").unwrap();
        std::fs::write(v0.join("index"), "0\n").unwrap();

        let v1 = sysfs.join("video1");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::write(v1.join("name"), "HD Pro Webcam C920\n").unwrap();
        std::fs::write(v1.join("index"), "1\n").unwrap();

        let none = sysfs.join("no-links");
        let cams = scan_v4l2(sysfs, &none, &none);
        assert_eq!(cams.len(), 2);
        assert_eq!(cams[0].name, "HD Pro Webcam C920");
        assert_eq!(cams[0].index, 0);
        assert_eq!(cams[1].index, 1);
        assert!(!cams[0].usb, "nothing says it is on USB");
        assert_eq!(cams[0].address(), "/dev/video0");
    }

    /// A computer's devices in a temporary folder, laid out as Linux lays them out.
    #[cfg(unix)]
    struct Computer(tempfile::TempDir);

    #[cfg(unix)]
    impl Computer {
        fn new() -> Self {
            let tmp = tempdir().unwrap();
            for dir in ["class", "by-id", "by-path"] {
                std::fs::create_dir(tmp.path().join(dir)).unwrap();
            }
            Self(tmp)
        }

        /// Puts a camera at `node`, below `bus` in the device tree.
        fn camera(&self, node: &str, name: &str, bus: &str) {
            let place = self.0.path().join("devices").join(bus).join(node);
            std::fs::create_dir_all(&place).unwrap();
            std::fs::write(place.join("name"), name).unwrap();
            std::fs::write(place.join("index"), "0").unwrap();
            let class = self.0.path().join("class").join(node);
            std::os::unix::fs::symlink(place, class).unwrap();
        }

        fn unplug(&self, node: &str) {
            std::fs::remove_file(self.0.path().join("class").join(node)).unwrap();
        }

        fn link(&self, dir: &str, name: &str, node: &str) {
            let link = self.0.path().join(dir).join(name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(format!("../../{node}"), link).unwrap();
        }

        fn scan(&self) -> Vec<DiscoveredCamera> {
            let at = |dir: &str| self.0.path().join(dir);
            scan_v4l2(&at("class"), &at("by-id"), &at("by-path"))
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_camera_keeps_its_address_when_its_number_changes() {
        let pc = Computer::new();
        pc.camera("video0", "C920", "usb1/1-2");
        pc.link("by-id", "usb-C920-video-index0", "video0");
        pc.link("by-path", "port-2-video-index0", "video0");
        let before = pc.scan().remove(0);
        assert!(before.usb);
        assert!(before.address().ends_with("by-id/usb-C920-video-index0"));

        pc.unplug("video0");
        pc.camera("video1", "C920", "usb1/1-3");
        pc.link("by-id", "usb-C920-video-index0", "video1");
        let after = pc.scan().remove(0);
        assert_eq!(after.node(), "/dev/video1");
        assert_eq!(after.address(), before.address());
    }

    #[cfg(unix)]
    #[test]
    fn two_cameras_alike_are_told_apart_by_their_ports() {
        let pc = Computer::new();
        pc.camera("video0", "C920", "usb1/1-2");
        pc.camera("video2", "C920", "usb1/1-3");
        // One name for both, so the link leads to the one plugged in last.
        pc.link("by-id", "usb-C920-video-index0", "video2");
        pc.link("by-path", "port-2-video-index0", "video0");
        pc.link("by-path", "port-3-video-index0", "video2");
        let cams = pc.scan();
        assert!(cams[0].address().ends_with("by-path/port-2-video-index0"));
        assert!(cams[1].address().ends_with("by-path/port-3-video-index0"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_still_to_come_does_not_make_an_identity_shared() {
        let pc = Computer::new();
        pc.camera("video0", "C920", "usb1/1-2");
        pc.link("by-id", "usb-C920-AAA-video-index0", "video0");
        pc.link("by-path", "port-2-video-index0", "video0");
        pc.camera("video2", "C920", "usb1/1-3");
        let cams = pc.scan();
        assert!(!cams[0].id_shared);
        assert_eq!(cams[1].lasting_link(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_boards_own_sensor_keeps_its_number() {
        let pc = Computer::new();
        pc.camera("video1", "vi-output, imx219", "platform/tegra-vi");
        pc.link("by-path", "platform-tegra-vi-video-index0", "video1");
        let sensor = pc.scan().remove(0);
        assert!(!sensor.usb);
        assert_eq!(sensor.address(), "/dev/video1");
    }

    #[cfg(unix)]
    #[test]
    fn each_source_says_how_it_is_connected() {
        let pc = Computer::new();
        pc.camera("video0", "C920", "usb1/1-2");
        pc.camera("video1", "imx219", "platform/tegra-vi");
        pc.camera("video2", "Dummy", "virtual/video4linux");
        let class = pc.0.path().join("class");
        for (source, want) in [
            ("/dev/video0", CameraConnection::Usb),
            ("/dev/video1", CameraConnection::Csi),
            ("/dev/video2", CameraConnection::Other),
            ("/dev/video9", CameraConnection::Usb),
            (
                "/dev/v4l/by-id/usb-C920-video-index0",
                CameraConnection::Usb,
            ),
            ("rtsp://cam.local/live", CameraConnection::Network),
            ("/home/clips/door.mp4", CameraConnection::Other),
        ] {
            assert_eq!(connection_in(&class, source), want, "{source}");
        }
    }
}
