//! Model class to GIAP event label, for the two models the Pond can run: COCO's 80 classes, and
//! the same 80 with `parcel` added at the end (`docs/architecture/parcel-detector.md`).

use anyhow::{bail, Result};

/// The class a parcel-trained model adds after COCO's 80.
const PARCEL: usize = 80;

/// The classes a loaded model was trained on, told apart by how many it scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassSet {
    /// COCO alone. It has no parcel, so luggage stands in for one.
    Coco,
    /// COCO and a parcel class. Luggage is only luggage.
    CocoAndParcel,
}

impl ClassSet {
    /// The set for a YOLOX output of `[1, rows, 5 + classes]`; an unknown count is refused, since
    /// its labels would be guesses.
    pub fn from_output_shape(shape: &[i64]) -> Result<Self> {
        match shape {
            [1, _, 85] => Ok(Self::Coco),
            [1, _, 86] => Ok(Self::CocoAndParcel),
            _ => bail!(
                "the vision model's output is {shape:?}; expected 80 COCO classes, or those and a parcel"
            ),
        }
    }

    /// How many classes the model scores.
    pub fn len(self) -> usize {
        match self {
            Self::Coco => PARCEL,
            Self::CocoAndParcel => PARCEL + 1,
        }
    }

    /// The GIAP label for a class, or `None` (plain `"motion"`) when not home-relevant.
    pub fn label(self, class_idx: usize) -> Option<&'static str> {
        match (self, class_idx) {
            (_, 0) => Some("person"),
            // bird, cat, dog
            (_, 14..=16) => Some("pet"),
            // backpack, handbag, suitcase
            (Self::Coco, 24 | 26 | 28) => Some("package"),
            (Self::CocoAndParcel, PARCEL) => Some("package"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_home_relevant_classes_and_ignores_the_rest() {
        for set in [ClassSet::Coco, ClassSet::CocoAndParcel] {
            assert_eq!(set.label(0), Some("person"));
            assert_eq!(set.label(15), Some("pet")); // cat
            assert_eq!(set.label(16), Some("pet")); // dog
            assert_eq!(set.label(2), None); // car, not home-relevant
            assert_eq!(set.label(79), None); // toothbrush
        }
    }

    #[test]
    fn a_bag_is_a_parcel_only_to_a_model_that_knows_no_parcels() {
        for bag in [24, 26, 28] {
            assert_eq!(ClassSet::Coco.label(bag), Some("package"));
            assert_eq!(ClassSet::CocoAndParcel.label(bag), None);
        }
        assert_eq!(ClassSet::CocoAndParcel.label(80), Some("package"));
        assert_eq!(ClassSet::Coco.label(80), None);
    }

    #[test]
    fn the_output_shape_says_which_classes_a_model_has() {
        let of = |shape: &[i64]| ClassSet::from_output_shape(shape).ok();
        assert_eq!(of(&[1, 3549, 85]), Some(ClassSet::Coco));
        assert_eq!(of(&[1, 3549, 86]), Some(ClassSet::CocoAndParcel));
        assert_eq!(of(&[1, 3549, 6]), None, "a one-class model has no people");
        assert_eq!(of(&[3549, 85]), None);
        assert_eq!(ClassSet::Coco.len() + 5, 85);
        assert_eq!(ClassSet::CocoAndParcel.len() + 5, 86);
    }
}
