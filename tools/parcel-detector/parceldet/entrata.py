"""Street and entrance photos from Entrata 1200 (Fotoshi, Hugging Face): the scenes a doorstep camera
sees, from 63 countries, as negatives and as backgrounds for synthetic parcels.

Its labels say whether a photo shows an entrance, not whether it holds a parcel, so a photo is used
only once it is listed in `reviewed.txt`."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

from PIL import Image

from . import licenses
from .fetch import FetchError, download, each
from .records import ImageRecord

SOURCE = "entrata-1200"
#: Pinned, so the photos reviewed are the photos trained on.
REVISION = "d9b1efe62cd4756517ae94eeb8dda19b9b3f5bd6"
FILES = f"https://huggingface.co/datasets/fotoshi/entrata-1200-v1/resolve/{REVISION}"
PARTS = ("train", "test")
#: The longest side kept: the detector sees 416, and 2,048 would take five times the disk.
LONGEST = 1024


def _photo(row: dict, folder: Path) -> ImageRecord:
    licenses.check(row["image_license"], SOURCE)
    path = folder / f"{row['id']}.jpg"
    if not path.exists():
        full = download(f"{FILES}/{row['part']}/{row['file_name']}", folder / f"{row['id']}.full")
        if hashlib.sha256(full.read_bytes()).hexdigest() != row["image_sha256"]:
            full.unlink()
            raise FetchError("not the published photo")
        with Image.open(full) as image:
            small = image.convert("RGB")
        small.thumbnail((LONGEST, LONGEST), Image.Resampling.LANCZOS)
        small.save(path, quality=92)
        full.unlink()
    with Image.open(path) as image:
        width, height = image.size
    return ImageRecord(path=str(path), source=SOURCE, licence=row["image_license"],
                       attribution=f"{row['credit']}, {row['source_url']}", location=f"{SOURCE}/{row['id']}",
                       width=width, height=height)


def fetch(data_dir: Path) -> tuple[list[ImageRecord], list[str]]:
    """Every photo's record, and why any was left out."""
    rows = []
    for part in PARTS:
        listing = download(f"{FILES}/{part}/metadata.jsonl", data_dir / "downloads" / SOURCE / f"{part}.jsonl")
        rows += [json.loads(line) | {"part": part} for line in listing.read_text(encoding="utf-8").splitlines()]
    return each(rows, lambda row: _photo(row, data_dir / SOURCE), lambda row: row["id"])
