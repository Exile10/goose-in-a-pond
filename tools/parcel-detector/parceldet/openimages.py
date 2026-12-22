"""Real photos from Open Images: boxes to find, and scenes checked by a person to hold none.

Only the validation and test parts are read: their lists are small (about 206 MB) and every label in
them was checked by a person. Google does not vouch for each photo's licence, so a photo is taken
only when its own row says CC BY 2.0, and it is credited to its author."""

from __future__ import annotations

import csv
import random
import urllib.request
from collections import defaultdict
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path

from PIL import Image

from . import PARCEL_CLASS
from .records import Box, ImageRecord

LISTS = "https://storage.googleapis.com/openimages"
PHOTOS = "https://open-images-dataset.s3.amazonaws.com"
PARTS = ("validation", "test")
SOURCE = "open-images"
LICENCE_URL = "https://creativecommons.org/licenses/by/2.0/"
LICENCE = "CC-BY-2.0"

BOX = "/m/025dyy"
#: What the old proxy mistook for parcels, and where parcels are left: the negatives worth most.
WANTED_NEGATIVES = {
    "/m/01940j": "backpack", "/m/080hkjn": "handbag", "/m/01s55n": "suitcase", "/m/05gqfk": "plastic bag",
    "/m/02dgv": "door", "/m/04m6gz": "porch", "/m/01lynh": "stairs", "/m/0fm3zh": "flowerpot",
    "/m/09j5n": "footwear",
}


@dataclass(frozen=True)
class Photo:
    part: str
    id: str
    attribution: str
    #: Left, top, width and height of each box, as fractions of the photo.
    boxes: tuple[tuple[float, float, float, float], ...] = ()


def list_urls(part: str) -> dict[str, str]:
    return {
        "boxes": f"{LISTS}/v5/{part}-annotations-bbox.csv",
        "labels": f"{LISTS}/v5/{part}-annotations-human-imagelabels-boxable.csv",
        "photos": f"{LISTS}/2018_04/{part}/{part}-images-with-rotation.csv",
    }


def choose(part: str, boxes: Iterable[dict], labels: Iterable[dict], photos: Iterable[dict],
           negatives: int, seed: int) -> list[Photo]:
    """Every photo whose boxes are all drawn one by one, and up to `negatives` photos of bags, doors
    and the like that a person checked and found no box in."""
    drawn, unclear, scenes = defaultdict(list), set(), set()
    for row in boxes:
        if row["LabelName"] in WANTED_NEGATIVES:
            scenes.add(row["ImageID"])
        if row["LabelName"] != BOX:
            continue
        # A crowd under one box, or a picture of a box, teaches the wrong shape.
        if row["IsGroupOf"] == "1" or row["IsDepiction"] == "1":
            unclear.add(row["ImageID"])
        left, top = float(row["XMin"]), float(row["YMin"])
        drawn[row["ImageID"]].append((left, top, float(row["XMax"]) - left, float(row["YMax"]) - top))
    # Only a checked "no" makes a negative: an unlabelled photo may hold a box nobody marked.
    boxless = {row["ImageID"] for row in labels if row["LabelName"] == BOX and float(row["Confidence"]) == 0}
    credits = {row["ImageID"]: f"{row['Author'] or 'unknown author'}, {row['OriginalLandingURL']}"
               for row in photos if row["License"] == LICENCE_URL and row["Rotation"] in ("", "0", "0.0")}
    found = [Photo(part, i, credits[i], tuple(b)) for i, b in sorted(drawn.items())
             if i in credits and i not in unclear]
    without = sorted(i for i in (scenes & boxless) - drawn.keys() if i in credits)
    random.Random(seed).shuffle(without)
    return found + [Photo(part, i, credits[i]) for i in without[:negatives]]


def _download(url: str, path: Path) -> Path:
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        partial = path.with_name(path.name + ".part")
        with urllib.request.urlopen(url, timeout=60) as response, partial.open("wb") as out:
            while chunk := response.read(1 << 20):
                out.write(chunk)
        partial.rename(path)
    return path


def photos(data_dir: Path, negatives: int, seed: int) -> list[Photo]:
    """The photos to use, downloading the lists that name them but no photo."""
    chosen = []
    for part in PARTS:
        rows = {}
        for name, url in list_urls(part).items():
            path = _download(url, data_dir / "downloads" / SOURCE / f"{part}-{name}.csv")
            with path.open(encoding="utf-8", newline="") as lines:
                rows[name] = list(csv.DictReader(lines))
        chosen += choose(part, **rows, negatives=negatives, seed=seed)
    return chosen


def record(photo: Photo, path: Path) -> ImageRecord:
    with Image.open(path) as image:
        width, height = image.size
    return ImageRecord(
        path=str(path), source=SOURCE, licence=LICENCE, attribution=photo.attribution,
        location=f"{SOURCE}/{photo.id}", width=width, height=height,
        boxes=tuple(Box(x * width, y * height, w * width, h * height, PARCEL_CLASS) for x, y, w, h in photo.boxes))


def fetch(chosen: list[Photo], data_dir: Path) -> tuple[list[ImageRecord], list[str]]:
    """The photos' records, and why any photo was left out."""
    records, missed = [], []
    for photo in chosen:
        try:
            path = _download(f"{PHOTOS}/{photo.part}/{photo.id}.jpg", data_dir / SOURCE / f"{photo.id}.jpg")
            records.append(record(photo, path))
        except OSError as error:
            missed.append(f"{photo.id}: {error}")
    return records, missed
