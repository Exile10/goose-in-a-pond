# Parcel detector pipeline

Builds the dataset for the Pond's general parcel detector, and decides whether a trained model may
ship. The design and what is still missing: `docs/architecture/parcel-detector.md`.

```bash
python3 -m venv .venv && .venv/bin/pip install -e '.[test]'
.venv/bin/python -m pytest -q
```

| Command | What it does |
|---|---|
| `python -m parceldet fetch` | Downloads the sources in `sources.json`. The licence is checked first and the published checksum before unpacking. Four sources need a browser: it says where to save the file |
| `python -m parceldet fetch-photos` | Downloads photos of boxes and of bags from Open Images, and street and entrance photos from Entrata 1200: about 1.1 GB, of which 206 MB is Open Images' lists. `--count-only` stops after those and says what matches |
| `python -m parceldet build --teacher yolox_nano.onnx --backgrounds scenes.jsonl` | Reads the sources, adds synthetic parcels and hard negatives to every parcel-free scene, labels COCO's classes with the teacher, and writes `train`, `val` and `test` split by scene, with `ATTRIBUTION.md` |
| `python -m parceldet judge model.onnx --teacher yolox_nano.onnx --test data/test.jsonl` | Holds a trained 81-class model to `gate.json`. Exits 1 with every reason when it may not ship |

`yolox_nano.onnx` is the model the Pond already downloads, in `models/vision` of its data folder.
A photo nobody checked for parcels is used only when `reviewed.txt` lists it. The list was
made from sheets of thumbnails, 1,282 photos of the 1,628; anything unclear at that size, and the 151
photos on sheets that would not open, were left out. Everything lands in `data/`, which git ignores. A household's own frames are records of kind
`household`, and are only ever test data.
