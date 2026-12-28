//! What the cameras plugged in now ask of the stored list: a new one is added, and a bare
//! `/dev/videoN` becomes the lasting address of the camera that is there. Nothing is ever taken
//! off the list here; an unplugged camera keeps its entry.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use pond_core::user_data::domain::settings::Settings;
use pond_core::user_data::domain::vision as policy;

use crate::discovery::{detect_v4l2_cameras, node_of, DiscoveredCamera};

const MAIN_KEY: &str = "vision_camera_url";
const EXTRA_KEY: &str = "vision_extra_cameras";
pub(crate) const REMOVED_KEY: &str = "vision_removed_cameras";

/// The longest name made from what a camera calls itself.
const MAX_NAME_CHARS: usize = 40;

/// One look at the plugged-in cameras.
pub(crate) struct Look<'a> {
    pub cameras: &'a [DiscoveredCamera],
    /// The node an address leads to now, or `None` when nothing is there.
    pub node_of: &'a dyn Fn(&str) -> Option<String>,
    /// The node each camera being captured was opened at, by its id.
    pub open: &'a HashMap<String, String>,
    /// Nodes seen too recently to know whether the system has yet to give them a link.
    pub unsettled: &'a HashSet<PathBuf>,
}

/// One change to the stored list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// A stored number became the lasting address of the camera at it.
    Pinned { camera: String },
    /// The home had no main camera address, and this one was found.
    FoundMain { camera: String },
    /// A camera nobody had listed was added.
    Added { camera: String, address: String },
}

impl Change {
    /// The setting this change is in.
    pub fn key(&self, main_id: &str) -> &'static str {
        match self {
            Change::FoundMain { .. } => MAIN_KEY,
            Change::Pinned { camera } if camera == main_id => MAIN_KEY,
            Change::Pinned { .. } | Change::Added { .. } => EXTRA_KEY,
        }
    }
}

/// Brings `settings` up to date with `look`, and says what changed and in which settings. The
/// caller has checked that cameras and vision are allowed.
pub(crate) fn settle(settings: &mut Settings, look: &Look<'_>) -> (Vec<Change>, HashSet<String>) {
    let main_id = policy::camera_id(settings);
    let mut changes = Vec::new();
    let mut keys = HashSet::new();

    if let Some(address) = lasting_address(&settings.vision_camera_url, &main_id, look) {
        settings.vision_camera_url = address;
        changes.push(Change::Pinned {
            camera: main_id.clone(),
        });
    }
    for camera in &mut settings.vision_extra_cameras {
        if let Some(address) = lasting_address(&camera.url, camera.id.trim(), look) {
            camera.url = address;
            changes.push(Change::Pinned {
                camera: camera.id.trim().to_string(),
            });
        }
    }

    if settings.vision_camera_url.trim().is_empty() {
        // The camera already in use as the main one keeps its place when another is plugged in.
        let in_use = look
            .open
            .get(&main_id)
            .and_then(|node| look.cameras.iter().find(|c| c.node() == *node));
        // A board's own sensor stays found rather than stored: its number is its name.
        if let Some(found) = in_use
            .or_else(|| first_free(settings, look))
            .filter(|c| c.usb && !look.unsettled.contains(&c.path))
        {
            settings.vision_camera_url = found.address();
            changes.push(Change::FoundMain {
                camera: main_id.clone(),
            });
        }
    }

    let new: Vec<&DiscoveredCamera> = free(settings, look).filter(|c| c.usb).collect();
    for camera in new {
        let id = unused_name(settings, &camera.name);
        let address = camera.address();
        settings.vision_extra_cameras.push(policy::CameraSource {
            id: id.clone(),
            url: address.clone(),
            audio_url: String::new(),
            listen_for_deliveries: false,
        });
        changes.push(Change::Added {
            camera: id,
            address,
        });
    }

    keys.extend(changes.iter().map(|c| c.key(&main_id).to_string()));
    let before = settings.vision_removed_cameras.clone();
    let listed = listed_nodes(settings, look);
    remember_names(&mut settings.vision_removed_cameras, look.cameras, |c| {
        before.contains(&c.address()) && !listed.contains(&c.node())
    });
    // Listing a camera by its number is adding it by hand, which its lasting address shows only now.
    let addresses: Vec<&str> = std::iter::once(settings.vision_camera_url.as_str())
        .chain(settings.vision_extra_cameras.iter().map(|c| c.url.as_str()))
        .collect();
    let ports: Vec<&Path> = look
        .cameras
        .iter()
        .filter(|c| listed.contains(&c.node()))
        .filter_map(|c| c.by_path.as_deref())
        .collect();
    settings.vision_removed_cameras.retain(|removed| {
        !addresses.contains(&removed.as_str()) && !ports.contains(&Path::new(removed))
    });
    if settings.vision_removed_cameras != before {
        keys.insert(REMOVED_KEY.to_string());
    }
    (changes, keys)
}

/// Completes `after.vision_removed_cameras`, which was `before`, with the other names of each
/// camera just taken off the list, while it can still be told from another of its make. Looks at no
/// device while cameras or vision are off.
pub fn remember_removed_names(before: &[String], after: &mut Settings) {
    let is_new = after
        .vision_removed_cameras
        .iter()
        .any(|r| !before.contains(r));
    if is_new && after.cameras_enabled && after.vision_enabled {
        let look = Look {
            cameras: &detect_v4l2_cameras(),
            node_of: &node_of,
            open: &HashMap::new(),
            unsettled: &HashSet::new(),
        };
        remember_new_names(before, after, &look);
    }
}

fn remember_new_names(before: &[String], after: &mut Settings, look: &Look<'_>) {
    let listed = listed_nodes(after, look);
    let new: Vec<String> = after
        .vision_removed_cameras
        .iter()
        .filter(|r| !before.contains(r))
        .cloned()
        .collect();
    remember_names(&mut after.vision_removed_cameras, look.cameras, |c| {
        let by_id = c.by_id.as_deref().filter(|_| !c.id_shared);
        let names = [Some(c.path.as_path()), by_id, c.by_path.as_deref()];
        !listed.contains(&c.node())
            && names
                .into_iter()
                .flatten()
                .any(|name| new.iter().any(|r| Path::new(r) == name))
    });
}

/// Adds to `removed` both links of each camera that `is_removed`: which of them is its address
/// changes when another camera of its make comes or goes.
fn remember_names(
    removed: &mut Vec<String>,
    cameras: &[DiscoveredCamera],
    is_removed: impl Fn(&DiscoveredCamera) -> bool,
) {
    for camera in cameras
        .iter()
        .filter(|c| c.usb && c.index == 0 && is_removed(c))
    {
        // Of two cameras alike, one has the identity link that is also the other's.
        let by_id = camera.by_id.as_ref().or_else(|| {
            cameras
                .iter()
                .find(|c| c.id_shared && c.name == camera.name && c.index == camera.index)
                .and_then(|c| c.by_id.as_ref())
        });
        for link in by_id.into_iter().chain(&camera.by_path) {
            let link = link.to_string_lossy().into_owned();
            if !removed.contains(&link) {
                removed.push(link);
            }
        }
    }
}

/// The nodes the listed cameras are at now.
fn listed_nodes(settings: &Settings, look: &Look<'_>) -> HashSet<String> {
    std::iter::once(settings.vision_camera_url.trim())
        .chain(settings.vision_extra_cameras.iter().map(|c| c.url.trim()))
        .filter(|source| policy::is_device(source))
        .filter_map(|source| (look.node_of)(source))
        .collect()
}

/// The first camera that may stand in for a main one nobody set.
pub(crate) fn first_free<'a>(settings: &Settings, look: &Look<'a>) -> Option<&'a DiscoveredCamera> {
    free(settings, look).next()
}

/// The address to store in place of `source` for `camera`: only when `source` is a bare number
/// with a camera at it now, or a name two cameras alike turned out to share while this one's
/// camera is known from being open.
fn lasting_address(source: &str, camera: &str, look: &Look<'_>) -> Option<String> {
    let source = source.trim();
    let node = if policy::is_numbered_node(source) {
        source.to_string()
    } else if look
        .cameras
        .iter()
        .any(|c| c.id_shared && c.by_id.as_deref().is_some_and(|l| l.as_os_str() == source))
    {
        look.open.get(camera)?.clone()
    } else {
        return None;
    };
    let there = look.cameras.iter().find(|c| c.node() == node)?;
    let link = there.lasting_link()?.to_string_lossy().into_owned();
    // It must lead to that same camera now, or the name would pass to another one.
    ((look.node_of)(&link).as_deref() == Some(node.as_str())).then_some(link)
}

/// The capture nodes that are nobody's yet: not listed, not open, not taken off the list.
fn free<'a>(
    settings: &Settings,
    look: &Look<'a>,
) -> impl Iterator<Item = &'a DiscoveredCamera> + 'a {
    let mut taken = listed_nodes(settings, look);
    taken.extend(look.open.values().cloned());
    let removed = settings.vision_removed_cameras.clone();
    let unsettled = look.unsettled.clone();
    look.cameras.iter().filter(move |c| {
        c.index == 0
            && !taken.contains(&c.node())
            && !removed.contains(&c.address())
            && !unsettled.contains(&c.path)
    })
}

/// A readable name for a camera that calls itself `name`, unlike every other camera's.
fn unused_name(settings: &Settings, name: &str) -> String {
    // Drivers give "USB Camera: USB Camera" as often as "USB Camera".
    let words: Vec<String> = name
        .split(':')
        .next()
        .unwrap_or_default()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut base: String = words.join("-").chars().take(MAX_NAME_CHARS).collect();
    base.truncate(base.trim_end_matches('-').len());
    if base.is_empty() {
        base = "camera".to_string();
    }
    let used = policy::camera_ids(settings);
    let is_free = |id: &String| !used.iter().any(|u| u.eq_ignore_ascii_case(id));
    std::iter::once(base.clone())
        .chain((2u32..).map(|n| format!("{base}-{n}")))
        .find(is_free)
        .unwrap_or(base)
}

#[cfg(test)]
pub(crate) mod fakes {
    use super::*;

    /// A USB camera at `/dev/video<n>` whose identity link is named after `serial`.
    pub fn usb(n: u32, name: &str, serial: &str) -> DiscoveredCamera {
        DiscoveredCamera {
            path: format!("/dev/video{n}").into(),
            name: name.into(),
            index: 0,
            usb: true,
            by_id: Some(format!("/dev/v4l/by-id/usb-{serial}-video-index0").into()),
            by_path: Some(format!("/dev/v4l/by-path/port-{serial}-video-index0").into()),
            id_shared: false,
        }
    }

    /// The node `source` leads to among `cameras`.
    pub fn node_among(cameras: &[DiscoveredCamera], source: &str) -> Option<String> {
        cameras
            .iter()
            .find(|c| {
                [Some(&c.path), c.by_id.as_ref(), c.by_path.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|link| link.as_os_str() == source)
            })
            .map(DiscoveredCamera::node)
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::{node_among, usb};
    use super::*;

    const DESK: &str = "/dev/v4l/by-id/usb-desk-video-index0";
    const YARD: &str = "/dev/v4l/by-id/usb-yard-video-index0";

    fn home(main: &str) -> Settings {
        Settings {
            cameras_enabled: true,
            vision_enabled: true,
            vision_camera_id: "c920".into(),
            vision_camera_url: main.into(),
            ..Settings::default()
        }
    }

    /// What is stored of the home's cameras.
    fn stored(settings: &Settings) -> (String, Vec<policy::CameraSource>) {
        (
            settings.vision_camera_url.clone(),
            settings.vision_extra_cameras.clone(),
        )
    }

    fn look_at(
        settings: &mut Settings,
        cameras: &[DiscoveredCamera],
        open: &[(&str, &str)],
    ) -> (Vec<Change>, HashSet<String>) {
        settle(
            settings,
            &Look {
                cameras,
                node_of: &|source| node_among(cameras, source),
                open: &open
                    .iter()
                    .map(|(id, node)| (id.to_string(), node.to_string()))
                    .collect(),
                unsettled: &HashSet::new(),
            },
        )
    }

    #[test]
    fn a_stored_number_becomes_the_lasting_address_of_the_camera_there_once() {
        let cameras = [usb(0, "C920", "desk")];
        let mut settings = home("/dev/video0");
        let (changes, keys) = look_at(&mut settings, &cameras, &[]);
        assert_eq!(settings.vision_camera_url, DESK);
        assert_eq!(changes.len(), 1);
        assert_eq!(keys, HashSet::from([MAIN_KEY.to_string()]));

        let settled = stored(&settings);
        let (changes, keys) = look_at(&mut settings, &cameras, &[]);
        assert!(changes.is_empty() && keys.is_empty());
        assert_eq!(stored(&settings), settled);
    }

    #[test]
    fn a_stored_number_with_nothing_at_it_is_left_alone() {
        let mut settings = home("/dev/video0");
        let (changes, _) = look_at(&mut settings, &[usb(2, "Yard", "yard")], &[]);
        assert_eq!(settings.vision_camera_url, "/dev/video0");
        assert_eq!(
            changes,
            [Change::Added {
                camera: "yard".into(),
                address: YARD.into()
            }],
            "the camera that is there is a new one, never the missing one"
        );
    }

    #[test]
    fn a_link_that_moved_since_the_look_binds_nothing() {
        let cameras = [usb(0, "C920", "desk")];
        let mut settings = home("/dev/video0");
        let (changes, _) = settle(
            &mut settings,
            &Look {
                cameras: &cameras,
                node_of: &|source| match source {
                    DESK => Some("/dev/video4".into()),
                    other => node_among(&cameras, other),
                },
                open: &HashMap::new(),
                unsettled: &HashSet::new(),
            },
        );
        assert_eq!(settings.vision_camera_url, "/dev/video0");
        assert!(changes.is_empty());
    }

    #[test]
    fn a_new_camera_is_added_once_and_keeps_its_entry_through_an_unplug() {
        let both = [usb(0, "C920", "desk"), usb(2, "Yard Cam: Yard Cam", "yard")];
        let mut settings = home(DESK);
        let (_, keys) = look_at(&mut settings, &both, &[]);
        assert_eq!(keys, HashSet::from([EXTRA_KEY.to_string()]));
        assert_eq!(settings.vision_extra_cameras[0].id, "yard-cam");
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);

        let settled = stored(&settings);
        for cameras in [&both[..1], &both[..], &[usb(7, "Yard Cam", "yard")]] {
            look_at(&mut settings, cameras, &[]);
            assert_eq!(stored(&settings), settled);
        }
    }

    #[test]
    fn a_removed_camera_stays_removed_until_it_is_listed_again() {
        let cameras = [usb(0, "C920", "desk"), usb(2, "Yard", "yard")];
        let mut settings = home(DESK);
        settings.vision_removed_cameras = vec![YARD.into()];
        let (changes, _) = look_at(&mut settings, &cameras, &[]);
        assert!(changes.is_empty());

        settings.vision_extra_cameras = vec![policy::CameraSource {
            id: "yard".into(),
            url: "/dev/video2".into(),
            audio_url: String::new(),
            listen_for_deliveries: false,
        }];
        let (_, keys) = look_at(&mut settings, &cameras, &[]);
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);
        assert!(settings.vision_removed_cameras.is_empty());
        assert!(keys.contains(REMOVED_KEY));
    }

    #[test]
    fn only_a_real_camera_is_added_by_itself() {
        let metadata = DiscoveredCamera {
            index: 1,
            ..usb(1, "C920", "metadata")
        };
        let sensor = DiscoveredCamera {
            usb: false,
            ..usb(3, "imx219", "sensor")
        };
        let mut settings = home("rtsp://porch");
        let (changes, _) = look_at(&mut settings, &[metadata, sensor], &[]);
        assert!(changes.is_empty(), "{changes:?}");
    }

    #[test]
    fn a_camera_plugged_in_later_never_takes_the_place_of_the_one_in_use() {
        let sensor = DiscoveredCamera {
            usb: false,
            by_id: None,
            by_path: None,
            ..usb(0, "imx219", "sensor")
        };
        let mut settings = home("");
        let open = [("c920", "/dev/video0")];
        look_at(&mut settings, &[sensor, usb(2, "Yard", "yard")], &open);
        assert_eq!(settings.vision_camera_url, "", "the sensor stays found");
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);

        let mut settings = home("");
        let cameras = [usb(0, "Yard", "yard"), usb(2, "C920", "desk")];
        look_at(&mut settings, &cameras, &[("c920", "/dev/video2")]);
        assert_eq!(settings.vision_camera_url, DESK);
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);
    }

    const LEFT: &str = "/dev/v4l/by-path/port-left-video-index0";
    const RIGHT: &str = "/dev/v4l/by-path/port-right-video-index0";

    /// A C920 with no serial number of its own, in the port `port`. `has_link` when the identity
    /// link that all of them share leads to it, `shared` when another one is plugged in too.
    fn alike(n: u32, port: &str, has_link: bool, shared: bool) -> DiscoveredCamera {
        DiscoveredCamera {
            by_id: has_link.then(|| DESK.into()),
            id_shared: has_link && shared,
            ..usb(n, "C920", port)
        }
    }

    #[test]
    fn a_removed_camera_stays_removed_when_its_twin_is_unplugged() {
        let both = [alike(0, "left", true, true), alike(2, "right", false, true)];
        let alone = [alike(2, "right", true, false)];
        let mut settings = home(LEFT);
        settings.vision_removed_cameras = vec![RIGHT.into()];
        for cameras in [&both[..], &alone[..], &both[..], &alone[..]] {
            let (changes, _) = look_at(&mut settings, cameras, &[]);
            assert!(changes.is_empty(), "{changes:?}");
        }
        let (_, keys) = look_at(&mut settings, &both, &[]);
        assert!(keys.is_empty(), "the names are stored once");
    }

    #[test]
    fn a_removed_camera_stays_removed_when_its_twin_is_plugged_in() {
        let mut settings = home("rtsp://porch");
        settings.vision_removed_cameras = vec![DESK.into()];
        look_at(&mut settings, &[alike(0, "left", true, false)], &[]);

        let both = [alike(0, "left", false, true), alike(2, "right", true, true)];
        look_at(&mut settings, &both, &[]);
        let urls: Vec<&str> = settings
            .vision_extra_cameras
            .iter()
            .map(|c| c.url.as_str())
            .collect();
        assert_eq!(urls, [RIGHT], "only the new one is added");
    }

    #[test]
    fn another_camera_in_a_removed_ones_port_is_added() {
        let mut settings = home("rtsp://porch");
        settings.vision_removed_cameras = vec![DESK.into()];
        look_at(&mut settings, &[usb(0, "C920", "desk")], &[]);
        let other = DiscoveredCamera {
            by_path: usb(0, "C920", "desk").by_path,
            ..usb(0, "Yard", "yard")
        };
        look_at(&mut settings, &[other], &[]);
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);
    }

    #[test]
    fn a_camera_removed_while_its_twin_is_away_is_remembered_by_both_names() {
        let cameras = [alike(2, "right", true, false)];
        let look = Look {
            cameras: &cameras,
            node_of: &|source| node_among(&cameras, source),
            open: &HashMap::new(),
            unsettled: &HashSet::new(),
        };
        let mut settings = home(LEFT);
        settings.vision_removed_cameras = vec![RIGHT.into()];
        remember_new_names(&[], &mut settings, &look);
        assert_eq!(settings.vision_removed_cameras, [RIGHT, DESK]);

        // The same camera, listed again under its other name, was not removed.
        let mut settings = home(DESK);
        settings.vision_removed_cameras = vec![RIGHT.into()];
        remember_new_names(&[], &mut settings, &look);
        assert_eq!(settings.vision_removed_cameras, [RIGHT]);
    }

    #[test]
    fn a_camera_whose_links_are_still_to_come_waits() {
        let bare = DiscoveredCamera {
            by_id: None,
            by_path: None,
            ..usb(0, "C920", "desk")
        };
        let cameras = [bare];
        let mut settings = home("");
        let mut look = |unsettled: &HashSet<PathBuf>| {
            settle(
                &mut settings,
                &Look {
                    cameras: &cameras,
                    node_of: &|source| node_among(&cameras, source),
                    open: &HashMap::new(),
                    unsettled,
                },
            )
            .0
        };
        assert!(look(&HashSet::from(["/dev/video0".into()])).is_empty());
        assert_eq!(look(&HashSet::new()).len(), 1);
        assert_eq!(settings.vision_camera_url, "/dev/video0");
    }

    #[test]
    fn two_cameras_alike_are_two_entries_and_the_open_one_keeps_its_name() {
        // The shared identity link has moved to the one plugged in last.
        let first = DiscoveredCamera {
            by_id: None,
            ..usb(0, "C920", "left")
        };
        let second = DiscoveredCamera {
            by_id: Some(DESK.into()),
            id_shared: true,
            ..usb(2, "C920", "right")
        };
        let mut settings = home(DESK);
        look_at(&mut settings, &[first, second], &[("c920", "/dev/video0")]);
        assert_eq!(
            settings.vision_camera_url,
            "/dev/v4l/by-path/port-left-video-index0"
        );
        assert_eq!(settings.vision_extra_cameras.len(), 1);
        assert_eq!(settings.vision_extra_cameras[0].id, "c920-2");
        assert_eq!(
            settings.vision_extra_cameras[0].url,
            "/dev/v4l/by-path/port-right-video-index0"
        );
    }

    #[test]
    fn a_main_camera_that_was_found_is_stored_so_its_name_cannot_move() {
        let cameras = [usb(0, "C920", "desk"), usb(2, "Yard", "yard")];
        let mut settings = home("");
        look_at(&mut settings, &cameras, &[]);
        assert_eq!(settings.vision_camera_url, DESK);
        assert_eq!(settings.vision_extra_cameras[0].url, YARD);

        look_at(&mut settings, &cameras[1..], &[]);
        assert_eq!(settings.vision_camera_url, DESK, "unplugged, not replaced");
    }
}
