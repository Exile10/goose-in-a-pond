//! Where the asking phone is, as its app sent it with one message: a name, a point, or both.
//! It lives for that turn only: the engine's stored message names it while the turn runs and loses
//! it when the turn ends (`location::without_device_place`). Its `Debug` prints neither.

use std::fmt;

/// Longest phone place a turn carries; a locality and its town fit well within it.
pub const DEVICE_PLACE_MAX_CHARS: usize = 80;

/// What a phone's place is called when the phone sent a point and no name.
const UNNAMED_PLACE: &str = "Current location";

/// A point on Earth rounded to two decimals, about 1 km. It can only be made rounded.
#[derive(Clone, Copy, PartialEq)]
pub struct PlacePoint {
    lat: f64,
    lon: f64,
}

impl PlacePoint {
    /// `lat` and `lon` rounded, or `None` when they are no point on Earth or are `(0, 0)`, which
    /// is how an unset position reads.
    pub fn rounded(lat: f64, lon: f64) -> Option<Self> {
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        // Adding zero turns -0.0 into 0.0, so one place has one spelling.
        let round = |degrees: f64| (degrees * 100.0).round() / 100.0 + 0.0;
        let (lat, lon) = (round(lat), round(lon));
        (lat != 0.0 || lon != 0.0).then_some(Self { lat, lon })
    }

    /// Degrees north.
    pub fn lat(&self) -> f64 {
        self.lat
    }

    /// Degrees east.
    pub fn lon(&self) -> f64 {
        self.lon
    }
}

impl fmt::Debug for PlacePoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PlacePoint(withheld)")
    }
}

/// Where the asking phone is: always a name, a point, or both.
#[derive(Clone, PartialEq)]
pub struct DevicePlace {
    name: Option<String>,
    point: Option<PlacePoint>,
}

impl DevicePlace {
    /// The place a phone sent, or `None` when it sent neither a usable name nor a point. The name
    /// comes from a client, so it is cleaned as a prompt field and loses `<` and `>`, which could
    /// otherwise close the `<system-context>` it is written into.
    pub fn new(name: Option<&str>, point: Option<PlacePoint>) -> Option<Self> {
        let name = name
            .map(|said| {
                crate::prompts::sanitize_field(said, DEVICE_PLACE_MAX_CHARS)
                    .replace(['<', '>'], "")
                    .trim()
                    .to_string()
            })
            .filter(|cleaned| !cleaned.is_empty());
        (name.is_some() || point.is_some()).then_some(Self { name, point })
    }

    /// The name the phone gave the place, such as "Westlands, Nairobi".
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Where it is, to about 1 km.
    pub fn point(&self) -> Option<PlacePoint> {
        self.point
    }

    /// What to call the place when showing it.
    pub fn label(&self) -> &str {
        self.name().unwrap_or(UNNAMED_PLACE)
    }

    /// Whether `said` is this place's own name, whole or up to its first comma.
    pub fn is_called(&self, said: &str) -> bool {
        let said = said.trim().to_lowercase();
        let Some(name) = self.name().map(str::to_lowercase) else {
            return false;
        };
        let first = name.split(',').next().unwrap_or_default().trim();
        !said.is_empty() && (said == name || said == first)
    }
}

impl fmt::Debug for DevicePlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePlace")
            .field("named", &self.name.is_some())
            .field("point", &self.point.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_rounded_to_two_decimals_and_a_wrong_one_dropped() {
        let at = PlacePoint::rounded(-1.267_61, 36.810_84).unwrap();
        assert_eq!((at.lat(), at.lon()), (-1.27, 36.81));
        assert_eq!(
            PlacePoint::rounded(-0.001, 36.8).unwrap().lat().to_string(),
            "0"
        );
        for (lat, lon) in [
            (91.0, 0.0),
            (0.0, -180.5),
            (f64::NAN, 36.8),
            (-1.2, f64::INFINITY),
            (0.0, 0.0),
        ] {
            assert_eq!(PlacePoint::rounded(lat, lon), None, "{lat} {lon}");
        }
    }

    #[test]
    fn a_place_needs_a_name_or_a_point() {
        let point = PlacePoint::rounded(-1.27, 36.81);
        assert_eq!(DevicePlace::new(None, None), None);
        assert_eq!(DevicePlace::new(Some("  <> "), None), None);
        assert_eq!(
            DevicePlace::new(Some(" "), point).unwrap().label(),
            "Current location"
        );
        let named = DevicePlace::new(Some(" Westlands,\n Nairobi "), None).unwrap();
        assert_eq!(named.name(), Some("Westlands, Nairobi"));
    }

    #[test]
    fn a_place_answers_to_its_whole_name_and_its_first_part_only() {
        let place = DevicePlace::new(Some("Westlands, Nairobi"), None).unwrap();
        for said in ["westlands, nairobi", " Westlands "] {
            assert!(place.is_called(said), "{said}");
        }
        for said in ["Nairobi", "", "West"] {
            assert!(!place.is_called(said), "{said}");
        }
    }

    #[test]
    fn debug_prints_neither_the_name_nor_the_numbers() {
        let place = DevicePlace::new(Some("Westlands"), PlacePoint::rounded(-1.27, 36.81));
        let printed = format!("{place:?} {:?}", place.as_ref().unwrap().point());
        for private in ["Westlands", "1.27", "36.81"] {
            assert!(!printed.contains(private), "{printed}");
        }
    }
}
