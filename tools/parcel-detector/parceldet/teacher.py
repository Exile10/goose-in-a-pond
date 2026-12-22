"""The current YOLOX-Nano as a teacher: it labels COCO's 80 classes on every training image, so the
81-class model keeps person and pet detection without training on COCO's own images. Preprocessing
and decoding match the Pond's (crates/pond-adapters-vision-onnx: preprocess.rs, decode.rs)."""

from __future__ import annotations

import numpy as np
from PIL import Image

from . import INPUT_SIZE
from .records import Box

STRIDES = (8, 16, 32)
COCO_CLASSES = 80


def letterbox(img: Image.Image, size: int = INPUT_SIZE) -> tuple[np.ndarray, float]:
    """BGR planes at 0-255 on grey 114 padding at the bottom-right, and the scale applied."""
    w, h = img.size
    ratio = min(size / w, size / h)
    nw, nh = max(1, round(w * ratio)), max(1, round(h * ratio))
    resized = img.convert("RGB").resize((nw, nh), Image.Resampling.BILINEAR)
    planes = np.full((3, size, size), 114.0, dtype=np.float32)
    rgb = np.asarray(resized, dtype=np.float32)
    planes[0, :nh, :nw] = rgb[:, :, 2]
    planes[1, :nh, :nw] = rgb[:, :, 1]
    planes[2, :nh, :nw] = rgb[:, :, 0]
    return planes[None], ratio


def decode(preds: np.ndarray, num_classes: int, size: int = INPUT_SIZE, score: float = 0.25) -> list[tuple]:
    """(cx, cy, w, h, score, class) in input pixels, before non-maximum suppression."""
    preds = preds.reshape(-1, 5 + num_classes)
    out, row = [], 0
    for stride in STRIDES:
        grid = size // stride
        for gy in range(grid):
            for gx in range(grid):
                p = preds[row]
                row += 1
                if p[4] <= score:
                    continue
                cls = int(np.argmax(p[5:]))
                s = float(p[4] * p[5 + cls])
                if s <= score:
                    continue
                out.append((float(p[0] + gx) * stride, float(p[1] + gy) * stride,
                            float(np.exp(p[2]) * stride), float(np.exp(p[3]) * stride), s, cls))
    return out


def iou(a: Box, b: Box) -> float:
    ix = max(0.0, min(a.x + a.w, b.x + b.w) - max(a.x, b.x))
    iy = max(0.0, min(a.y + a.h, b.y + b.h) - max(a.y, b.y))
    inter = ix * iy
    union = a.w * a.h + b.w * b.h - inter
    return inter / union if union > 0 else 0.0


def nms(boxes: list[tuple[Box, float]], threshold: float = 0.45) -> list[Box]:
    """Per class, highest score first."""
    kept: list[Box] = []
    for box, _ in sorted(boxes, key=lambda bs: -bs[1]):
        if all(k.cls != box.cls or iou(k, box) < threshold for k in kept):
            kept.append(box)
    return kept


class Detector:
    """A YOLOX model run as the Pond runs it: labels an image in its own pixels. The 80-class model is
    the teacher, and an 81-class one is what the gate judges."""

    def __init__(self, model_path: str, num_classes: int, score: float = 0.35):
        import onnxruntime as ort

        self.session = ort.InferenceSession(model_path, providers=["CPUExecutionProvider"])
        self.input = self.session.get_inputs()[0].name
        self.num_classes = num_classes
        self.score = score

    def label(self, img: Image.Image) -> list[Box]:
        tensor, ratio = letterbox(img)
        (preds,) = self.session.run(None, {self.input: tensor})
        raw = decode(preds, self.num_classes, score=self.score)
        boxes = [(Box((cx - w / 2) / ratio, (cy - h / 2) / ratio, w / ratio, h / ratio, cls), s)
                 for cx, cy, w, h, s, cls in raw]
        return nms(boxes)
