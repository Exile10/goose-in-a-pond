import hashlib
import json
import random
import zipfile
from pathlib import Path

import pytest
from PIL import Image

from parceldet import PARCEL_CLASS, coco, fetch, licenses, records, split, synth

ROOT = Path(__file__).resolve().parent.parent


def source(**changes) -> fetch.Source:
    base = {"name": "demo", "title": "Demo", "licence": "CC-BY-4.0", "attribution": "Someone",
            "url": "https://example.test/x", "parcel_labels": ("package",)}
    return fetch.Source(**{**base, **changes})


def record(location: str, kind: str = "real", **changes) -> records.ImageRecord:
    return records.ImageRecord(path=f"{location}.jpg", source="demo", licence=changes.pop("licence", "CC-BY-4.0"),
                               attribution="Someone", location=location, width=10, height=10, kind=kind, **changes)


def test_every_listed_source_carries_an_allowed_licence():
    assert len(fetch.load(ROOT / "sources.json")) == 5


@pytest.mark.parametrize("licence", ["CC-BY-NC-SA-4.0", "CC-BY-SA-4.0", "GPL-3.0", "", "unknown"])
def test_a_licence_off_the_list_is_refused_before_a_download(licence, tmp_path, monkeypatch):
    monkeypatch.setattr(fetch.urllib.request, "urlopen", lambda *a, **k: pytest.fail("asked for the file"))
    with pytest.raises(licenses.LicenceRefused):
        fetch.fetch(source(licence=licence), tmp_path)
    with pytest.raises(licenses.LicenceRefused):
        record("door", licence=licence)


def zipped(tmp_path: Path, name: str, files: dict[str, bytes]) -> Path:
    path = tmp_path / "downloads" / f"{name}.zip"
    path.parent.mkdir(parents=True)
    with zipfile.ZipFile(path, "w") as bundle:
        for member, data in files.items():
            bundle.writestr(member, data)
    return path


def test_a_file_that_is_not_the_published_one_is_not_unpacked(tmp_path):
    archive = zipped(tmp_path, "demo", {"a.txt": b"a"})
    with pytest.raises(fetch.FetchError, match="checksum"):
        fetch.fetch(source(md5="0" * 32), tmp_path)
    assert not (tmp_path / "demo").exists()
    folder = fetch.fetch(source(md5=hashlib.md5(archive.read_bytes()).hexdigest()), tmp_path)
    assert (folder / "a.txt").read_bytes() == b"a"


def test_an_archive_may_not_write_outside_its_folder(tmp_path):
    zipped(tmp_path, "demo", {"../../escaped.txt": b"x"})
    with pytest.raises(fetch.FetchError, match="outside"):
        fetch.fetch(source(), tmp_path)
    assert not list(tmp_path.parent.glob("escaped.txt"))


def test_a_source_behind_an_account_says_where_to_put_the_file(tmp_path):
    with pytest.raises(fetch.FetchError, match="demo.zip"):
        fetch.fetch(source(by_hand=True), tmp_path)


def coco_folder(tmp_path: Path, label: str = "Package") -> Path:
    names = ["door_jpg.rf.aaa.jpg", "door_jpg.rf.bbb.jpg", "porch.jpg"]
    for name in names:
        Image.new("RGB", (40, 30)).save(tmp_path / name)
    (tmp_path / "_annotations.coco.json").write_text(json.dumps({
        "images": [{"id": i, "file_name": n, "width": 40, "height": 30} for i, n in enumerate(names)],
        "categories": [{"id": 1, "name": label}, {"id": 2, "name": "forklift"}],
        "annotations": [{"image_id": 0, "category_id": 1, "bbox": [1, 2, 3, 4]},
                        {"image_id": 0, "category_id": 2, "bbox": [5, 5, 5, 5]}]}))
    return tmp_path


def test_only_parcel_labels_are_read_and_copies_of_a_photo_share_a_scene(tmp_path):
    found = {Path(r.path).name: r for r in coco.read(source(), coco_folder(tmp_path))}
    assert found["door_jpg.rf.aaa.jpg"].boxes == (records.Box(1, 2, 3, 4, PARCEL_CLASS),)
    assert found["door_jpg.rf.aaa.jpg"].location == found["door_jpg.rf.bbb.jpg"].location
    assert found["porch.jpg"].location != found["door_jpg.rf.aaa.jpg"].location


def test_a_source_whose_labels_do_not_match_is_an_error_not_a_set_of_negatives(tmp_path):
    with pytest.raises(ValueError, match="none of its labels"):
        coco.read(source(), coco_folder(tmp_path, label="carton"))


def test_a_scene_never_crosses_the_split_and_a_household_is_only_ever_tested():
    images = [record(f"scene-{i % 60}") for i in range(600)] + [record(f"home-{i}", "household") for i in range(20)]
    parts = split.split(images)
    scenes = {name: {r.location for r in part} for name, part in parts.items()}
    assert not scenes["train"] & scenes["test"] and not scenes["train"] & scenes["val"]
    assert not scenes["val"] & scenes["test"]
    assert all(r.kind != "household" for name in ("train", "val") for r in parts[name])
    assert sum(r.kind == "household" for r in parts["test"]) == 20


def test_records_survive_the_file_and_credit_what_needs_it(tmp_path):
    images = [record("a", boxes=(records.Box(1, 2, 3, 4, PARCEL_CLASS),)),
              record("b", licence="CC0-1.0")]
    records.write(images, tmp_path / "r.jsonl")
    assert records.read(tmp_path / "r.jsonl") == images
    assert records.attribution(images).count("- **demo**") == 1


def test_composites_box_every_parcel_inside_the_frame_and_repeat_from_a_seed():
    scene = Image.new("RGB", (320, 240), (90, 110, 90))
    placed = 0
    for seed in range(60):
        image, boxes = synth.composite(scene, random.Random(seed))
        assert image.size == scene.size
        placed += len(boxes)
        for b in boxes:
            assert b.cls == PARCEL_CLASS and b.w > 0 and b.h > 0
            assert 0 <= b.x and 0 <= b.y and b.x + b.w <= 320 and b.y + b.h <= 240
    assert placed >= 60
    first, again = (synth.composite(scene, random.Random(7)) for _ in range(2))
    assert first[1] == again[1] and first[0].tobytes() == again[0].tobytes()


@pytest.mark.parametrize("kind", synth.DISTRACTORS)
def test_each_hard_negative_draws_something(kind):
    drawn = synth.draw_distractor(random.Random(3), 80, kind)
    assert drawn.kind == kind and drawn.image.getchannel("A").getextrema()[1] > 0


def test_a_hard_negative_changes_the_scene():
    scene = Image.new("RGB", (320, 240), (90, 110, 90))
    assert synth.hard_negative(scene, random.Random(1)).tobytes() != scene.tobytes()
