"""Split by scene, never by image: a location group is wholly in train, val or test, so the test
numbers measure scenes the model never saw. Household frames are always test."""

from __future__ import annotations

import hashlib

from .records import ImageRecord

#: Shares of location groups, not of images.
SHARES = (("train", 0.8), ("val", 0.1), ("test", 0.1))


def split_of(location: str, salt: str = "parceldet-v1") -> str:
    """A group's split, fixed by a hash of its name so it never moves between runs."""
    digest = hashlib.sha256(f"{salt}:{location}".encode()).digest()
    point = int.from_bytes(digest[:8], "big") / 2**64
    edge = 0.0
    for name, share in SHARES:
        edge += share
        if point < edge:
            return name
    return SHARES[-1][0]


def split(records: list[ImageRecord]) -> dict[str, list[ImageRecord]]:
    out: dict[str, list[ImageRecord]] = {name: [] for name, _ in SHARES}
    for record in records:
        name = "test" if record.kind == "household" else split_of(record.location)
        out[name].append(record)
    return out
