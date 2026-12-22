"""Downloads a source from sources.json: the licence is checked before a byte is asked for, and the
file's published checksum before it is unpacked."""

from __future__ import annotations

import hashlib
import json
import shutil
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path

from . import licenses


@dataclass(frozen=True)
class Source:
    name: str
    title: str
    licence: str
    attribution: str
    url: str
    #: The labels in the source that mean a parcel; any other label is ignored.
    parcel_labels: tuple[str, ...]
    #: The checksum its publisher lists; empty when it lists none.
    md5: str = ""
    #: Downloaded by hand from its page, which wants an account or a choice of format.
    by_hand: bool = False
    checked: str = ""


class FetchError(RuntimeError):
    """A source that could not be fetched, and what to do about it."""


def load(path: Path) -> list[Source]:
    """The manifest, with every licence checked."""
    sources = []
    for raw in json.loads(path.read_text(encoding="utf-8")):
        raw["parcel_labels"] = tuple(raw["parcel_labels"])
        source = Source(**raw)
        licenses.check(source.licence, source.name)
        sources.append(source)
    return sources


def _md5(path: Path) -> str:
    digest = hashlib.md5(usedforsecurity=False)
    with path.open("rb") as data:
        while chunk := data.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def fetch(source: Source, data_dir: Path) -> Path:
    """The source's unpacked folder, downloaded first when it is not there yet."""
    licenses.check(source.licence, source.name)
    target = data_dir / source.name
    if target.is_dir():
        return target
    archive = data_dir / "downloads" / f"{source.name}.zip"
    archive.parent.mkdir(parents=True, exist_ok=True)
    if not archive.exists():
        if source.by_hand:
            raise FetchError(f"{source.name}: download it in COCO format from {source.url} and save it as {archive}")
        if not source.url.startswith("https://"):
            raise FetchError(f"{source.name}: refusing a download that is not HTTPS")
        partial = archive.with_suffix(".part")
        with urllib.request.urlopen(source.url, timeout=60) as response, partial.open("wb") as out:
            shutil.copyfileobj(response, out, 1 << 20)
        partial.rename(archive)
    if source.md5 and (found := _md5(archive)) != source.md5:
        raise FetchError(f"{source.name}: {archive} has checksum {found}, not {source.md5}; delete it and retry")
    unpack(archive, target)
    return target


def unpack(archive: Path, target: Path) -> None:
    """Unpacks into `target`, which appears only once everything is out."""
    staging = target.with_name(target.name + ".unpacking")
    shutil.rmtree(staging, ignore_errors=True)
    with zipfile.ZipFile(archive) as bundle:
        for member in bundle.namelist():
            if not (staging / member).resolve().is_relative_to(staging.resolve()):
                raise FetchError(f"{archive}: {member!r} would be written outside its folder")
        bundle.extractall(staging)
    staging.rename(target)
