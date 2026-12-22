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
| `python -m parceldet fetch-open-images` | Downloads photos of boxes from Open Images, and photos of bags, doors and stairs that a person checked and found no box in. Its lists are about 206 MB; `--count-only` stops after them and says how many photos match |
| `python -m parceldet build --teacher yolox_nano.onnx --backgrounds scenes.jsonl` | Reads the sources, adds synthetic parcels and hard negatives to every parcel-free scene, labels COCO's classes with the teacher, and writes `train`, `val` and `test` split by scene, with `ATTRIBUTION.md` |
| `python -m parceldet judge model.onnx --teacher yolox_nano.onnx --test data/test.jsonl` | Holds a trained 81-class model to `gate.json`. Exits 1 with every reason when it may not ship |

`yolox_nano.onnx` is the model the Pond already downloads, in `models/vision` of its data folder.
Everything lands in `data/`, which git ignores. A household's own frames are records of kind
`household`, and are only ever test data.
