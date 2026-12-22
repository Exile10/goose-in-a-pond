# A general parcel detector

Issue #956 asks for a detector with a parcel class, offered to the household and downloaded with
their consent, with the COCO proxy kept as the fallback. This is how that model is made so that it
works on any doorstep, not one, at no cost beyond hardware the project already has. The pipeline
lives in `tools/parcel-detector/`.

## The weakness it is built to avoid

A detector taught mostly on one household's camera learns that doorstep: its mat, its light, its
angle. It is excellent there and weaker everywhere else, and every home after the first pays for
it. So no single home's footage shapes the shared model:

| Source | Used for | Never used for |
|---|---|---|
| Public datasets with permissive licences | Training the shared model | - |
| Synthetic parcels on many public backgrounds | Training the shared model | - |
| The current YOLOX-Nano, as a teacher | Labelling COCO's 80 classes on every training image, so person and pet detection carry over | - |
| A household's own frames (the Pond's confirmed parcels) | Testing the shared model on scenes it never saw, and tuning that home's threshold and doorstep zone | Training the shared model |
| Frames households contribute with consent (later) | Widening the training data, one location group each | - |

## The model

YOLOX-Nano (Apache-2.0), the model the Pond runs today, at the same 416 x 416 input, fine-tuned to
**81 classes**: COCO's 80 in COCO's order, and `parcel` at index 80. The ONNX and TensorRT path, the
decoder and the person tracker stay as they are; only the class count and the label map change, and
the label map stops treating backpacks, handbags and suitcases as parcels when the model has a parcel
class. It is offered as a recommended model and downloaded only with consent (#956); without it the
COCO proxy stays.

## Data

Every image carries a record: its source, licence (SPDX), attribution, and **location group**, the
scene it was taken in. A source whose licence is not on the allowlist (`CC0-1.0`, `CC-BY-4.0`,
`Apache-2.0`, `MIT`) is refused before anything is downloaded; share-alike and non-commercial
licences are left out, since the model ships in a product. `ATTRIBUTION.md` is generated from the
records, as CC BY requires.

Sources checked on 2026-12-17, and listed in `sources.json` unless noted:

| Source | Licence | What it adds |
|---|---|---|
| Roboflow "Packages" | CC0-1.0 | 26 real photos of parcels at apartment and house doors; downloaded by hand |
| Parcel2D Real (FZI / KIT, Zenodo 8031971) | CC-BY-4.0 | About 400 real photos of cuboid parcels |
| "warehouse parcel detection 4" (Roboflow Universe) | CC-BY-4.0 | 3,500 photos of parcels; needs a free Roboflow key |
| Warehouse synthetic (Hugging Face `Mact0/warehouse-object-detection`) | CC-BY-4.0 | 6,200 rendered warehouse images with a box class; 9.8 GB, not listed yet |

Left out: SCD (CC BY-NC-SA), PackDet (CC BY-NC), the QuailModel sample (CC BY-NC-SA).

**Synthetic parcels** fill what the real sets lack: doorsteps, hallways and porches of many kinds,
at night and in rain. Parcels are drawn procedurally (boxes in perspective with tape and labels,
padded mailers, poly bags, envelopes) and composited onto public backgrounds, with randomised size,
position, occlusion, lighting, blur, noise, JPEG quality and a greyscale night view. Every composite
belongs to its background's location group.

**Hard negatives** teach what is not a parcel: bags being carried, shoes, doormats, pets, plant
pots, shadows and light patches. Most of the old proxy's false alarms were these.

## Splits and the release gate

Images are split **by location group**, never by image, so a scene is wholly in training, validation
or test. The test split holds whole groups the model never saw, and the household clips recorded for
#956 (`vision_eval`) are test data only.

A model is released only when, on unseen location groups:

- parcel recall at IoU 0.5 is at least the gate's floor,
- false parcels per thousand negative frames stay under its ceiling,
- person recall does not fall below the teacher's by more than the tolerance (so tracking does not
  regress),
- the test split holds parcels, people and frames without a parcel (an empty one refuses), and
- no single location group falls below the per-group floor, so one kind of scene cannot hide behind
  an average.

The numbers live in `tools/parcel-detector/gate.json`, and the report records each group's result.

## Training

On a Mac's GPU with PyTorch's MPS backend, from Megvii's YOLOX (Apache-2.0), starting from the
released YOLOX-Nano weights. A run takes hours; nothing leaves the machine, and nothing is paid for.
The result is exported to ONNX at 416 x 416 and checked against the gate before it is offered.

## Status

| Part | State |
|---|---|
| Source manifest, licence allowlist, checked download, per-image records, attribution | Built (`tools/parcel-detector`) |
| Location-grouped split | Built |
| Synthetic parcels and hard negatives | Built (procedural, 2D); a Blender renderer is a later option |
| Parcel-free doorstep backgrounds to draw on | **Not chosen**: a permissive public set is still to be picked; without it the synthetic step has little to work with |
| Teacher labels from YOLOX-Nano | Built |
| Evaluation by location group and the release gate | Built |
| Training and ONNX export | Not built; no dataset has been downloaded and no model trained |
| The Pond side: 81-class label map, consent download, model choice | Not built |
