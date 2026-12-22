"""python -m parceldet: fetch the sources, build the dataset, and judge a trained model."""

from __future__ import annotations

import argparse
import dataclasses
import json
import random
import sys
from pathlib import Path

from PIL import Image

from . import (
    NUM_CLASSES,
    PARCEL_CLASS,
    coco,
    evaluate,
    fetch,
    openimages,
    records,
    split,
    synth,
)
from .teacher import COCO_CLASSES, Detector

HERE = Path(__file__).resolve().parent.parent
#: The credit for composites, whose backgrounds carry their own records.
SYNTHETIC = "synthetic parcels"


def fetch_sources(args: argparse.Namespace) -> int:
    failed = 0
    for source in fetch.load(args.sources):
        try:
            print(f"{source.name}: {fetch.fetch(source, args.data)}")
        except (fetch.FetchError, OSError) as error:
            failed += 1
            print(f"not fetched: {error}", file=sys.stderr)
    return 1 if failed else 0


def fetch_open_images(args: argparse.Namespace) -> int:
    chosen = openimages.photos(args.data, args.negatives, args.seed)
    boxed = sum(bool(photo.boxes) for photo in chosen)
    print(f"{openimages.SOURCE}: {boxed} photos with boxes, {len(chosen) - boxed} without")
    if args.count_only:
        return 0
    found, missed = openimages.fetch(chosen, args.data)
    records.write(found, args.data / f"{openimages.SOURCE}.jsonl")
    for reason in missed:
        print(f"not fetched: {reason}", file=sys.stderr)
    print(f"{openimages.SOURCE}: {len(found)} photos fetched, {len(missed)} left out")
    return 0 if found else 1


def _synthesise(real: list[records.ImageRecord], out: Path, each: int, seed: int) -> list[records.ImageRecord]:
    """`each` composites and one hard negative on every parcel-free background, in its own group."""
    made = []
    out.mkdir(parents=True, exist_ok=True)
    for background in (r for r in real if not r.boxes):
        picture = Image.open(background.path).convert("RGB")
        for n in range(each + 1):
            rng = random.Random(f"{seed}:{background.location}:{n}")
            image, boxes = (synth.hard_negative(picture, rng), []) if n == each else synth.composite(picture, rng)
            path = out / f"{background.location.replace('/', '_')}-{n}.jpg"
            image.save(path, quality=95)
            made.append(dataclasses.replace(background, path=str(path), source=f"{SYNTHETIC} on {background.source}",
                                            boxes=tuple(boxes), kind="synthetic"))
    return made


def build(args: argparse.Namespace) -> int:
    everything = []
    for source in fetch.load(args.sources):
        folder = args.data / source.name
        if folder.is_dir():
            everything += coco.read(source, folder)
        else:
            print(f"{source.name}: not fetched, left out", file=sys.stderr)
    listed = args.data / f"{openimages.SOURCE}.jsonl"
    if listed.is_file():
        everything += records.read(listed)
    else:
        print(f"{openimages.SOURCE}: not fetched, left out", file=sys.stderr)
    if args.backgrounds:
        everything += records.read(args.backgrounds)
    if not everything:
        print("no source is fetched; run `python -m parceldet fetch` first", file=sys.stderr)
        return 1
    everything += _synthesise(everything, args.data / "synthetic", args.each, args.seed)
    teacher = Detector(str(args.teacher), COCO_CLASSES)
    labelled = [dataclasses.replace(r, boxes=r.boxes + tuple(teacher.label(Image.open(r.path))))
                for r in everything]
    for name, part in split.split(labelled).items():
        records.write(part, args.data / f"{name}.jsonl")
        print(f"{name}: {len(part)} images in {len({r.location for r in part})} groups")
    (args.data / "ATTRIBUTION.md").write_text(records.attribution(labelled), encoding="utf-8")
    return 0


def judge(args: argparse.Namespace) -> int:
    test = [r for path in args.test for r in records.read(path)]
    if not test:
        print("the test split is empty", file=sys.stderr)
        return 1
    predicted, taught = {}, {}
    model, teacher = Detector(str(args.model), NUM_CLASSES), Detector(str(args.teacher), COCO_CLASSES)
    for record in test:
        image = Image.open(record.path)
        predicted[record.path], taught[record.path] = model.label(image), teacher.label(image)
    parcels = evaluate.score(test, predicted, PARCEL_CLASS)
    people = evaluate.score(test, predicted, evaluate.PERSON)
    reasons = evaluate.verdict(evaluate.Gate.load(args.gate), parcels, people,
                               evaluate.score(test, taught, evaluate.PERSON))
    report = {"passes": not reasons, "reasons": reasons,
              "parcels": {group: dataclasses.asdict(counts) for group, counts in sorted(parcels.items())}}
    print(json.dumps(report, indent=2))
    return 1 if reasons else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="parceldet", description=__doc__)
    parser.add_argument("--data", type=Path, default=HERE / "data", help="where the images and records go")
    commands = parser.add_subparsers(required=True)
    step = commands.add_parser("fetch", help="download the licensed sources")
    step.add_argument("--sources", type=Path, default=HERE / "sources.json")
    step.set_defaults(run=fetch_sources)
    step = commands.add_parser("fetch-open-images", help="download photos of boxes, and of bags and doors without any")
    step.add_argument("--negatives", type=int, default=1500, help="photos without a box from each part")
    step.add_argument("--seed", type=int, default=1)
    step.add_argument("--count-only", action="store_true", help="download the lists, say how many photos match, and stop")
    step.set_defaults(run=fetch_open_images)
    step = commands.add_parser("build", help="make the train, val and test splits")
    step.add_argument("--sources", type=Path, default=HERE / "sources.json")
    step.add_argument("--teacher", type=Path, required=True, help="the current YOLOX-Nano, as ONNX")
    step.add_argument("--backgrounds", type=Path, help="records of more parcel-free scenes to draw on")
    step.add_argument("--each", type=int, default=4, help="composites on each background")
    step.add_argument("--seed", type=int, default=1)
    step.set_defaults(run=build)
    step = commands.add_parser("judge", help="hold a trained model to the release gate")
    step.add_argument("model", type=Path)
    step.add_argument("--teacher", type=Path, required=True)
    step.add_argument("--test", type=Path, nargs="+", required=True, help="test records, household ones included")
    step.add_argument("--gate", type=Path, default=HERE / "gate.json")
    step.set_defaults(run=judge)
    args = parser.parse_args(argv)
    return args.run(args)


if __name__ == "__main__":
    sys.exit(main())
