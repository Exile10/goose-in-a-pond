from PIL import Image

from parceldet import PARCEL_CLASS, openimages
from parceldet.records import Box

BAG = next(iter(openimages.WANTED_NEGATIVES))


def box(image: str, label: str = openimages.BOX, **changes) -> dict:
    return {"ImageID": image, "LabelName": label, "XMin": "0.1", "XMax": "0.5", "YMin": "0.2", "YMax": "0.4",
            "IsGroupOf": "0", "IsDepiction": "0"} | changes


def label(image: str, confidence: str, name: str = openimages.BOX) -> dict:
    return {"ImageID": image, "LabelName": name, "Confidence": confidence}


def photo(image: str, **changes) -> dict:
    return {"ImageID": image, "License": openimages.LICENCE_URL, "Author": "Ann", "Rotation": "",
            "OriginalLandingURL": f"https://photos.test/{image}"} | changes


def chosen(boxes, labels, photos, negatives=10) -> dict[str, openimages.Photo]:
    return {p.id: p for p in openimages.choose("test", boxes, labels, photos, negatives, seed=1)}


def test_a_photo_with_boxes_keeps_them_and_credits_its_author():
    found = chosen([box("a"), box("a", XMin="0.6", XMax="0.9")], [], [photo("a")])["a"]
    assert len(found.boxes) == 2 and found.attribution == "Ann, https://photos.test/a"


def test_a_crowd_or_a_picture_of_a_box_is_left_out():
    boxes = [box("crowd", IsGroupOf="1"), box("crowd"), box("drawing", IsDepiction="1")]
    assert chosen(boxes, [], [photo("crowd"), photo("drawing")]) == {}


def test_a_photo_under_another_licence_or_turned_is_left_out():
    photos = [photo("nc", License="https://creativecommons.org/licenses/by-nc/2.0/"), photo("turned", Rotation="270.0")]
    assert chosen([box("nc"), box("turned"), box("unlisted")], [], photos) == {}


def test_only_a_scene_checked_to_hold_no_box_is_a_negative():
    boxes = [box("checked", BAG), box("unsure", BAG), box("both", BAG), box("both")]
    labels = [label("checked", "0"), label("both", "0"), label("plain", "0"), label("unsure", "0", "/m/other")]
    found = chosen(boxes, labels, [photo(i) for i in ("checked", "unsure", "both", "plain")])
    assert found["checked"].boxes == ()
    assert found["both"].boxes, "a drawn box outweighs a checked no"
    assert found.keys() == {"checked", "both"}


def test_negatives_are_capped_and_the_same_every_time():
    ids = [f"n{i}" for i in range(20)]
    rows = [box(i, BAG) for i in ids], [label(i, "0") for i in ids], [photo(i) for i in ids]
    first = chosen(*rows, negatives=5)
    assert len(first) == 5 and first.keys() == chosen(*rows, negatives=5).keys()


def test_fractions_become_pixels_and_a_missing_photo_is_reported(tmp_path, monkeypatch):
    def download(url, path):
        if "gone" in url:
            raise OSError("404")
        path.parent.mkdir(parents=True, exist_ok=True)
        Image.new("RGB", (200, 100)).save(path)
        return path

    monkeypatch.setattr(openimages, "_download", download)
    photos = [openimages.Photo("test", "a", "Ann", ((0.25, 0.5, 0.5, 0.25),)), openimages.Photo("test", "gone", "Bo")]
    (kept,), missed = openimages.fetch(photos, tmp_path)
    assert kept.boxes == (Box(50, 50, 100, 25, PARCEL_CLASS),) and kept.location == "open-images/a"
    assert missed == ["gone: 404"]
