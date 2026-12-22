"""One record per training or test image: where it came from, under which licence, and which scene
(location group) it shows. Splits, attribution and the release gate all read these records."""

from __future__ import annotations

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path

from . import licenses


@dataclass(frozen=True)
class Box:
    """A labelled box in pixels: top-left corner, width and height, and the class index."""

    x: float
    y: float
    w: float
    h: float
    cls: int


@dataclass(frozen=True)
class ImageRecord:
    path: str
    source: str
    licence: str
    attribution: str
    #: The scene: every image of one doorstep, camera or rendered background shares it.
    location: str
    width: int
    height: int
    boxes: tuple[Box, ...] = field(default_factory=tuple)
    #: "real", "synthetic" or "household" (test only).
    kind: str = "real"

    def __post_init__(self) -> None:
        if self.kind != "household":
            licenses.check(self.licence, self.source)
        if self.kind not in {"real", "synthetic", "household"}:
            raise ValueError(f"unknown image kind {self.kind!r}")


def write(records: list[ImageRecord], path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as out:
        for record in records:
            out.write(json.dumps(asdict(record)) + "\n")


def read(path: Path) -> list[ImageRecord]:
    records = []
    with path.open(encoding="utf-8") as lines:
        for line in lines:
            raw = json.loads(line)
            raw["boxes"] = tuple(Box(**b) for b in raw.get("boxes", ()))
            records.append(ImageRecord(**raw))
    return records


def attribution(records: list[ImageRecord]) -> str:
    """ATTRIBUTION.md for the sources the model was trained on, as their licences require."""
    credited = sorted(
        {(r.source, r.licence, r.attribution) for r in records
         if r.kind != "household" and r.licence in licenses.NEEDS_ATTRIBUTION}
    )
    lines = ["# Training data attribution", "",
             "The Pond's parcel detector was trained on these sources:", ""]
    lines += [f"- **{source}** ({licence}): {credit}" for source, licence, credit in credited]
    return "\n".join(lines) + "\n"
