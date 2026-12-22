"""Builds the Pond's general parcel detector (docs/architecture/parcel-detector.md)."""

#: COCO's 80 classes keep their indices; the parcel class follows them.
PARCEL_CLASS = 80
NUM_CLASSES = 81
#: The Pond's detector input, unchanged (crates/pond-adapters-vision-onnx/src/classifier.rs).
INPUT_SIZE = 416
