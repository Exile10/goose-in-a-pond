import dataclasses
from pathlib import Path

import numpy as np
from PIL import Image

from parceldet import INPUT_SIZE, PARCEL_CLASS, evaluate, teacher
from parceldet.records import Box, ImageRecord

GATE = evaluate.Gate.load(Path(__file__).resolve().parent.parent / "gate.json")
PARCEL = Box(10, 10, 20, 20, PARCEL_CLASS)
PERSON = Box(50, 10, 20, 60, evaluate.PERSON)


def image(name: str, location: str, *boxes: Box) -> ImageRecord:
    return ImageRecord(path=name, source="demo", licence="CC0-1.0", attribution="", location=location,
                       width=100, height=100, boxes=boxes)


def judged(images, predicted, taught=None) -> list[str]:
    taught = {i.path: list(i.boxes) for i in images} if taught is None else taught
    return evaluate.verdict(GATE, evaluate.score(images, predicted, PARCEL_CLASS),
                            evaluate.score(images, predicted, evaluate.PERSON),
                            evaluate.score(images, taught, evaluate.PERSON))


def scenes():
    return [image("a", "door", PARCEL, PERSON), image("b", "porch", PARCEL), image("c", "yard")]


def test_a_model_that_finds_everything_passes():
    images = scenes()
    assert judged(images, {i.path: list(i.boxes) for i in images}) == []


def test_an_empty_test_split_is_a_refusal():
    assert len(judged([], {})) == 3
    only_parcels = [image("a", "door", PARCEL, PERSON)]
    assert judged(only_parcels, {"a": [PARCEL, PERSON]}) == ["the test split has no frame without a parcel"]


def test_a_weak_scene_cannot_hide_behind_the_average():
    porch = [image(f"p{i}", "porch", PARCEL) for i in range(10)]
    images = [image(f"d{i}", "door", PARCEL, PERSON) for i in range(90)] + porch + [image("n", "yard")]
    predicted = {i.path: list(i.boxes) for i in images} | {i.path: [] for i in porch}
    assert judged(images, predicted) == ["group porch: parcel recall 0.000 is under 0.7"]


def test_one_miss_in_a_photo_that_is_its_own_scene_does_not_refuse_the_model():
    images = [image(f"d{i}", f"photo-{i}", PARCEL, PERSON) for i in range(40)] + [image("n", "yard")]
    predicted = {i.path: list(i.boxes) for i in images} | {"d0": [PERSON]}
    assert judged(images, predicted) == []


def test_a_weak_source_cannot_hide_behind_the_average():
    images = [image(f"d{i}", f"photo-{i}", PARCEL, PERSON) for i in range(90)] + [image("n", "yard")]
    weak = [dataclasses.replace(image(f"w{i}", f"weak-{i}", PARCEL), source="hallways") for i in range(10)]
    predicted = {i.path: list(i.boxes) for i in images} | {i.path: [] for i in weak}
    assert judged(images + weak, predicted) == ["group source hallways: parcel recall 0.000 is under 0.7"]


def test_false_parcels_are_counted_against_the_frames_that_hold_none():
    images = scenes()
    perfect = {i.path: list(i.boxes) for i in images}
    extra = Box(70, 70, 20, 20, PARCEL_CLASS)
    assert judged(images, perfect | {"a": [PARCEL, PERSON, extra]}) == []
    assert "false parcels" in judged(images, perfect | {"c": [extra]})[0]


def test_losing_people_the_teacher_finds_is_a_refusal():
    assert "person recall" in judged(scenes(), {"a": [PARCEL], "b": [PARCEL]})[0]


def test_two_boxes_on_one_parcel_are_one_found_and_one_false():
    assert evaluate.match([PARCEL], [PARCEL, PARCEL], PARCEL_CLASS) == (1, 0, 1)


def test_the_letterbox_keeps_shape_and_channel_order_like_the_pond():
    planes, ratio = teacher.letterbox(Image.new("RGB", (832, 416), (10, 20, 30)))
    assert planes.shape == (1, 3, INPUT_SIZE, INPUT_SIZE) and ratio == 0.5
    assert planes[0, :, 0, 0].tolist() == [30, 20, 10]
    assert planes[0, :, -1, 0].tolist() == [114, 114, 114]


def test_decoding_reads_the_parcel_class_at_its_grid_cell():
    rows = sum((INPUT_SIZE // s) ** 2 for s in teacher.STRIDES)
    preds = np.zeros((1, rows, 86), dtype=np.float32)
    row = INPUT_SIZE // 8 * 2 + 3
    preds[0, row, :5] = [0.5, 0.5, 0.0, 0.0, 0.9]
    preds[0, row, 5 + PARCEL_CLASS] = 0.9
    ((cx, cy, w, h, score, cls),) = teacher.decode(preds, 81)
    # A record is written as JSON, which takes no numpy number.
    assert {type(v) for v in (cx, cy, w, h, score)} == {float}
    assert (cx, cy, w, h, cls) == (28, 20, 8, 8, PARCEL_CLASS) and abs(score - 0.81) < 1e-5


def test_overlapping_boxes_of_one_class_become_one():
    near = Box(11, 11, 20, 20, PARCEL_CLASS)
    assert teacher.nms([(PARCEL, 0.6), (near, 0.9), (PERSON, 0.5)]) == [near, PERSON]
