"""Evaluation by location group, and the release gate (gate.json). A model ships only when parcels
are found and false alarms stay rare on scenes it never saw, overall and in every single group."""

from __future__ import annotations

import json
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

from .records import Box, ImageRecord
from .teacher import iou

PERSON = 0


@dataclass
class Counts:
    found: int = 0
    missed: int = 0
    #: False boxes in every frame, and in the frames holding none of the class.
    false: int = 0
    false_in_negatives: int = 0
    frames: int = 0
    negative_frames: int = 0

    @property
    def recall(self) -> float:
        """Share of the labelled objects found; 1.0 with none labelled, which `verdict` refuses."""
        return self.found / self.labelled if self.labelled else 1.0

    @property
    def labelled(self) -> int:
        return self.found + self.missed

    def false_per_thousand_negatives(self) -> float:
        return 1000 * self.false_in_negatives / self.negative_frames if self.negative_frames else 0.0


def match(truth: list[Box], predicted: list[Box], cls: int, threshold: float = 0.5) -> tuple[int, int, int]:
    """(found, missed, false) for one class in one image, greedy by overlap."""
    gold = [b for b in truth if b.cls == cls]
    pred = [b for b in predicted if b.cls == cls]
    used: set[int] = set()
    found = 0
    for g in gold:
        best, best_iou = None, threshold
        for i, p in enumerate(pred):
            if i not in used and iou(g, p) >= best_iou:
                best, best_iou = i, iou(g, p)
        if best is not None:
            used.add(best)
            found += 1
    return found, len(gold) - found, len(pred) - len(used)


def score(records: list[ImageRecord], predictions: dict[str, list[Box]], cls: int) -> dict[str, Counts]:
    """Counts per location group and per source, plus the overall total under "*"."""
    groups: dict[str, Counts] = defaultdict(Counts)
    for record in records:
        found, missed, false = match(list(record.boxes), predictions.get(record.path, []), cls)
        negative = not any(b.cls == cls for b in record.boxes)
        for key in {record.location, f"source {record.source}", "*"}:
            c = groups[key]
            c.found += found
            c.missed += missed
            c.false += false
            c.false_in_negatives += false if negative else 0
            c.frames += 1
            c.negative_frames += int(negative)
    return dict(groups)


@dataclass(frozen=True)
class Gate:
    parcel_recall_min: float
    false_per_thousand_negatives_max: float
    person_recall_drop_max: float
    group_parcel_recall_min: float
    #: Fewer labelled parcels than this say nothing about a group: one web photo is a group of its
    #: own, and a single miss in it would refuse every model.
    group_parcels_min: int

    @classmethod
    def load(cls, path: Path) -> Gate:
        return cls(**json.loads(path.read_text()))


def verdict(gate: Gate, parcels: dict[str, Counts], people: dict[str, Counts],
            teacher_people: dict[str, Counts]) -> list[str]:
    """Every reason the model may not ship; empty means it passes."""
    reasons = []
    total = parcels.get("*", Counts())
    # A test set that cannot fail proves nothing, so an empty one is a refusal, not a pass.
    if not total.labelled:
        reasons.append("the test split has no labelled parcel")
    if not total.negative_frames:
        reasons.append("the test split has no frame without a parcel")
    if not teacher_people.get("*", Counts()).labelled:
        reasons.append("the test split has no labelled person")
    if total.recall < gate.parcel_recall_min:
        reasons.append(f"parcel recall {total.recall:.3f} is under {gate.parcel_recall_min}")
    if total.false_per_thousand_negatives() > gate.false_per_thousand_negatives_max:
        reasons.append(f"{total.false_per_thousand_negatives():.1f} false parcels per 1000 negative frames "
                       f"is over {gate.false_per_thousand_negatives_max}")
    drop = teacher_people.get("*", Counts()).recall - people.get("*", Counts()).recall
    if drop > gate.person_recall_drop_max:
        reasons.append(f"person recall fell {drop:.3f} below the teacher's, over {gate.person_recall_drop_max}")
    for group, counts in sorted(parcels.items()):
        if group != "*" and counts.labelled >= gate.group_parcels_min and counts.recall < gate.group_parcel_recall_min:
            reasons.append(f"group {group}: parcel recall {counts.recall:.3f} is under {gate.group_parcel_recall_min}")
    return reasons

