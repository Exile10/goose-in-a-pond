"""Synthetic parcels on many backgrounds, so the detector learns parcels rather than one doorstep.

Parcels are drawn procedurally: boxes in perspective with tape and a label, padded mailers, poly
bags and flat envelopes. Each is composited onto a background with random size, position, partial
occlusion, lighting, blur, noise, JPEG quality and sometimes a greyscale night view. A composite keeps
its background's location group, so the split still holds scenes apart."""

from __future__ import annotations

import io
import random
from dataclasses import dataclass

import numpy as np
from PIL import Image, ImageDraw, ImageEnhance, ImageFilter

from . import PARCEL_CLASS
from .records import Box

KINDS = ("box", "mailer", "poly_bag", "envelope")
CARDBOARD = [(176, 133, 90), (196, 152, 104), (150, 112, 74), (205, 170, 125)]
MAILER = [(230, 225, 210), (245, 245, 240), (220, 200, 150)]
POLY = [(40, 40, 45), (235, 235, 235), (60, 90, 150), (200, 60, 60), (120, 120, 120)]
TAPE = [(200, 170, 120), (230, 225, 215), (60, 60, 60), (190, 40, 40)]


@dataclass(frozen=True)
class Parcel:
    """A parcel image with transparency, and its kind."""

    image: Image.Image
    kind: str


def _jitter(rgb: tuple[int, int, int], rng: random.Random, amount: int = 18) -> tuple[int, int, int]:
    return tuple(max(0, min(255, c + rng.randint(-amount, amount))) for c in rgb)


def draw_parcel(rng: random.Random, size: int) -> Parcel:
    """One parcel about `size` pixels across, on a transparent ground."""
    kind = rng.choice(KINDS)
    w = size
    h = int(size * rng.uniform(0.55, 1.1)) if kind == "box" else int(size * rng.uniform(0.45, 0.8))
    canvas = Image.new("RGBA", (w, h + size // 2), (0, 0, 0, 0))
    draw = ImageDraw.Draw(canvas)
    if kind == "box":
        face = _jitter(rng.choice(CARDBOARD), rng)
        top = tuple(min(255, int(c * 1.12)) for c in face)
        side = tuple(int(c * 0.78) for c in face)
        depth = int(h * rng.uniform(0.25, 0.45))
        skew = int(w * rng.uniform(0.1, 0.3))
        front = [(0, depth), (w - skew, depth), (w - skew, depth + h), (0, depth + h)]
        lid = [(0, depth), (skew, 0), (w, 0), (w - skew, depth)]
        right = [(w - skew, depth), (w, 0), (w, h), (w - skew, depth + h)]
        draw.polygon(front, fill=face + (255,))
        draw.polygon(lid, fill=top + (255,))
        draw.polygon(right, fill=side + (255,))
        tape = _jitter(rng.choice(TAPE), rng, 10)
        mid = (w - skew) // 2
        band = max(2, w // 14)
        draw.polygon([(mid - band, depth), (mid + skew - band, 0), (mid + skew + band, 0), (mid + band, depth)],
                     fill=tape + (255,))
        draw.rectangle([mid - band, depth, mid + band, depth + h], fill=tape + (255,))
        if rng.random() < 0.8:
            lx = rng.randint(2, max(3, (w - skew) // 2))
            ly = depth + rng.randint(2, max(3, h // 2))
            draw.rectangle([lx, ly, lx + w // 4, ly + h // 5], fill=(245, 245, 245, 255))
        bottom = depth + h
    else:
        colour = rng.choice({"mailer": MAILER, "poly_bag": POLY, "envelope": MAILER}[kind])
        colour = _jitter(colour, rng)
        radius = h // 6 if kind == "poly_bag" else 2
        top = size // 4
        draw.rounded_rectangle([0, top, w - 1, top + h], radius=radius, fill=colour + (255,))
        if kind != "envelope" and rng.random() < 0.7:
            draw.rectangle([w // 5, top + h // 4, w // 5 + w // 3, top + h // 4 + h // 4], fill=(250, 250, 250, 255))
        bottom = top + h
    bbox = canvas.getbbox() or (0, 0, w, bottom)
    return Parcel(canvas.crop(bbox), kind)


#: What the COCO proxy reported as parcels on real doorsteps.
DISTRACTORS = ("bag", "shoes", "doormat", "plant_pot", "shadow", "light_patch")


def draw_distractor(rng: random.Random, size: int, kind: str | None = None) -> Parcel:
    """Something that is not a parcel, about `size` pixels across, on a transparent ground."""
    kind = kind or rng.choice(DISTRACTORS)
    w, h = size, max(8, int(size * rng.uniform(0.5, 1.1)))
    canvas = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    draw = ImageDraw.Draw(canvas)
    colour = tuple(rng.randint(20, 220) for _ in range(3)) + (255,)
    if kind == "bag":
        top = h // 3
        draw.arc([w // 4, 0, 3 * w // 4, 2 * top], 180, 360, fill=colour, width=max(2, w // 18))
        draw.polygon([(w // 8, top), (7 * w // 8, top), (w - 1, h - 1), (0, h - 1)], fill=colour)
    elif kind == "shoes":
        for left in (0, w // 2):
            draw.ellipse([left, h // 2, left + w // 2 - 2, h - 1], fill=colour)
            draw.rounded_rectangle([left, h // 4, left + w // 5, 3 * h // 4], radius=2, fill=colour)
    elif kind == "doormat":
        lean = w // 6
        draw.polygon([(lean, h // 2), (w - lean, h // 2), (w - 1, h - 1), (0, h - 1)], fill=colour)
        for y in range(h // 2, h, max(3, h // 10)):
            draw.line([(lean, y), (w - lean, y)], fill=(30, 30, 30, 255))
    elif kind == "plant_pot":
        rim = h // 2
        for _ in range(9):
            draw.line([(w // 2, rim), (rng.randint(0, w - 1), rng.randint(0, rim // 2))],
                      fill=(40, rng.randint(90, 160), 50, 255), width=max(2, w // 16))
        draw.polygon([(w // 4, rim), (3 * w // 4, rim), (2 * w // 3, h - 1), (w // 3, h - 1)], fill=colour)
    else:
        level = 0 if kind == "shadow" else 255
        alpha = rng.randint(60, 140)
        corners = [(rng.randint(0, w // 4), 0), (w - 1, rng.randint(0, h // 4)),
                   (rng.randint(3 * w // 4, w - 1), h - 1), (0, rng.randint(3 * h // 4, h - 1))]
        draw.polygon(corners, fill=(level, level, level, alpha))
    return Parcel(canvas.crop(canvas.getbbox()), kind)


def hard_negative(background: Image.Image, rng: random.Random, most: int = 3) -> Image.Image:
    """A frame with things that are not parcels, and so with no parcel box."""
    img = background.convert("RGB").copy()
    for _ in range(rng.randint(1, most)):
        _place_distractor(img, rng)
    return degrade(img, rng)


def _place_distractor(img: Image.Image, rng: random.Random) -> None:
    bw, bh = img.size
    thing = draw_distractor(rng, max(12, int(min(bw, bh) * rng.uniform(0.08, 0.35)))).image
    pw, ph = thing.size
    if pw >= bw or ph >= bh:
        return
    img.paste(thing, (rng.randint(0, bw - pw), rng.randint(int((bh - ph) * 0.35), bh - ph)), thing)


def _night(img: Image.Image) -> Image.Image:
    grey = img.convert("L")
    grey = ImageEnhance.Contrast(grey).enhance(1.3)
    return grey.convert("RGB")


def _covered(box: Box, x: int, y: int, w: int, h: int) -> float:
    """The share of `box` that something at (x, y) would hide."""
    across = min(box.x + box.w, x + w) - max(box.x, x)
    down = min(box.y + box.h, y + h) - max(box.y, y)
    return max(0, across) * max(0, down) / (box.w * box.h)


def composite(
    background: Image.Image, rng: random.Random, max_parcels: int = 3
) -> tuple[Image.Image, list[Box]]:
    """Parcels placed on a copy of `background`; returns the image and the parcel boxes."""
    img = background.convert("RGB").copy()
    bw, bh = img.size
    boxes: list[Box] = []
    # Behind the parcels, so a parcel is also learned beside what is not one.
    if rng.random() < 0.5:
        _place_distractor(img, rng)
    for _ in range(rng.randint(1, max_parcels)):
        size = int(min(bw, bh) * rng.uniform(0.06, 0.35))
        parcel = draw_parcel(rng, max(12, size)).image
        if rng.random() < 0.5:
            parcel = parcel.transpose(Image.Transpose.FLIP_LEFT_RIGHT)
        parcel = ImageEnhance.Brightness(parcel).enhance(rng.uniform(0.55, 1.25))
        pw, ph = parcel.size
        if pw >= bw or ph >= bh:
            continue
        # Parcels rest on the ground: the lower part of the frame, mostly.
        x = rng.randint(0, bw - pw)
        y = rng.randint(int((bh - ph) * 0.35), bh - ph)
        if any(_covered(box, x, y, pw, ph) > 0.4 for box in boxes):
            continue
        # Partial occlusion: a strip of the parcel left out, as by a door frame or a pot.
        if rng.random() < 0.25:
            alpha = parcel.getchannel("A")
            cut = ImageDraw.Draw(alpha)
            side = rng.choice(("left", "right"))
            strip = int(pw * rng.uniform(0.1, 0.35))
            cut.rectangle([0, 0, strip, ph] if side == "left" else [pw - strip, 0, pw, ph], fill=0)
            parcel.putalpha(alpha)
        img.paste(parcel, (x, y), parcel)
        visible = parcel.getchannel("A").getbbox()
        if visible:
            vx0, vy0, vx1, vy1 = visible
            boxes.append(Box(x + vx0, y + vy0, vx1 - vx0, vy1 - vy0, PARCEL_CLASS))
    return degrade(img, rng), boxes


def degrade(img: Image.Image, rng: random.Random) -> Image.Image:
    """Camera conditions: light, blur, sensor noise, night view and JPEG artefacts."""
    img = ImageEnhance.Brightness(img).enhance(rng.uniform(0.6, 1.3))
    img = ImageEnhance.Contrast(img).enhance(rng.uniform(0.8, 1.2))
    if rng.random() < 0.3:
        img = img.filter(ImageFilter.GaussianBlur(rng.uniform(0.5, 1.8)))
    if rng.random() < 0.2:
        img = _night(img)
    arr = np.asarray(img, dtype=np.float32)
    arr += np.random.default_rng(rng.randint(0, 2**31)).normal(0, rng.uniform(0, 8), arr.shape)
    img = Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8))
    out = io.BytesIO()
    img.save(out, "JPEG", quality=rng.randint(45, 92))
    out.seek(0)
    return Image.open(out).convert("RGB")
