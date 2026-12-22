"""Reads COCO annotation files into image records. Only a source's parcel labels are kept: the teacher
labels everything else, in COCO's own classes."""

from __future__ import annotations

import json
from collections import defaultdict
from pathlib import Path

from . import PARCEL_CLASS
from .fetch import Source
from .records import Box, ImageRecord


def _stem(name: str) -> str:
    """The photo behind a file name: Roboflow writes each augmented copy as `photo_jpg.rf.<hash>.jpg`,
    and copies of one photo must stay in one location group."""
    return name.split(".rf.")[0]


def read(source: Source, folder: Path) -> list[ImageRecord]:
    """Every image of `source` listed in a COCO file under `folder`."""
    wanted = {label.lower() for label in source.parcel_labels}
    records: dict[str, ImageRecord] = {}
    seen_labels: set[str] = set()
    for listing in sorted(folder.rglob("*.json")):
        raw = json.loads(listing.read_text(encoding="utf-8"))
        if not isinstance(raw, dict) or not {"images", "annotations", "categories"} <= raw.keys():
            continue
        names = {c["id"]: c["name"].lower() for c in raw["categories"]}
        seen_labels.update(names.values())
        boxes = defaultdict(list)
        for note in raw["annotations"]:
            if names.get(note["category_id"]) in wanted:
                boxes[note["image_id"]].append(Box(*map(float, note["bbox"]), PARCEL_CLASS))
        for image in raw["images"]:
            path = _find(listing.parent, folder, image["file_name"])
            if path is None:
                continue
            records[str(path)] = ImageRecord(
                path=str(path), source=source.name, licence=source.licence, attribution=source.attribution,
                location=f"{source.name}/{_stem(Path(image['file_name']).name)}",
                width=image["width"], height=image["height"], boxes=tuple(boxes[image["id"]]))
    if not records:
        raise ValueError(f"{source.name}: no COCO annotations with their images under {folder}")
    if not wanted & seen_labels:
        raise ValueError(f"{source.name}: none of its labels {sorted(seen_labels)} is one of {sorted(wanted)}")
    return list(records.values())


def _find(beside: Path, folder: Path, name: str) -> Path | None:
    for base in (beside, folder, beside / "images", folder / "images"):
        if (base / name).is_file():
            return base / name
    return None
