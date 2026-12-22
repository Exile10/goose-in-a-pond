import hashlib
import io
import json

import pytest
from PIL import Image

from parceldet import __main__, entrata, records


@pytest.fixture
def published(monkeypatch):
    """One photo in each part, served without a network; the test part's is not the one listed."""
    picture = io.BytesIO()
    Image.new("RGB", (2048, 1024)).save(picture, "JPEG")
    digest = hashlib.sha256(picture.getvalue()).hexdigest()

    def download(url, path):
        part = "train" if "/train/" in url else "test"
        path.parent.mkdir(parents=True, exist_ok=True)
        if url.endswith("metadata.jsonl"):
            path.write_text(json.dumps({"id": part, "file_name": f"{part}.jpeg", "image_license": "CC-BY-4.0",
                                        "credit": "Ann", "source_url": f"https://photos.test/{part}",
                                        "image_sha256": digest if part == "train" else "0" * 64}) + "\n")
        else:
            path.write_bytes(picture.getvalue())
        return path

    monkeypatch.setattr(entrata, "download", download)


def test_a_photo_is_shrunk_and_credited_and_one_that_is_not_the_published_file_is_refused(published, tmp_path):
    (kept,), missed = entrata.fetch(tmp_path)
    assert (kept.width, kept.height, kept.boxes) == (1024, 512, ())
    assert kept.location == "entrata-1200/train" and kept.attribution == "Ann, https://photos.test/train"
    assert missed == ["test: not the published photo"]
    assert not list(tmp_path.glob("entrata-1200/*.full"))


def test_only_reviewed_photos_are_used(tmp_path, capsys):
    photos = [records.ImageRecord(path=n, source="s", licence="CC-BY-4.0", attribution="", location=f"s/{n}",
                                  width=1, height=1) for n in ("clean", "parcel")]
    listing = tmp_path / "reviewed.txt"
    listing.write_text("# s/parcel\ns/clean\n")
    assert [r.path for r in __main__._reviewed(photos, listing)] == ["clean"]
    assert "1 left out" in capsys.readouterr().out
