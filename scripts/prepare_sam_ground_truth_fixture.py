#!/usr/bin/env python3
"""Generate a small synthetic microscopy image and exact instance ground truth for SAM checks."""

from __future__ import annotations

import argparse
import json
import shutil
from pathlib import Path

import numpy as np


SHAPE = (1, 512, 512)  # z, y, x
CHUNK = (1, 128, 128)


def write_group(path: Path, attributes: dict[str, object]) -> None:
    path.mkdir(parents=True, exist_ok=True)
    (path / "zarr.json").write_text(json.dumps({
        "zarr_format": 3,
        "node_type": "group",
        "attributes": attributes,
    }, indent=2) + "\n")


def write_array(path: Path, values: np.ndarray) -> None:
    path.mkdir(parents=True, exist_ok=True)
    data_type = {np.dtype("uint8"): "uint8", np.dtype("uint32"): "uint32"}[values.dtype]
    (path / "zarr.json").write_text(json.dumps({
        "zarr_format": 3,
        "node_type": "array",
        "shape": list(values.shape),
        "data_type": data_type,
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": list(CHUNK)}},
        "chunk_key_encoding": {"name": "default", "configuration": {"separator": "/"}},
        "fill_value": 0,
        "codecs": [{"name": "bytes", "configuration": {"endian": "little"}}],
        "dimension_names": ["z", "y", "x"],
    }, indent=2) + "\n")
    encoded = values.astype("<u4" if values.dtype == np.uint32 else "u1", copy=False)
    for z in range(0, values.shape[0], CHUNK[0]):
        for y in range(0, values.shape[1], CHUNK[1]):
            for x in range(0, values.shape[2], CHUNK[2]):
                chunk = np.zeros(CHUNK, dtype=encoded.dtype)
                source = encoded[z:z + CHUNK[0], y:y + CHUNK[1], x:x + CHUNK[2]]
                chunk[:source.shape[0], :source.shape[1], :source.shape[2]] = source
                target = path / "c" / str(z // CHUNK[0]) / str(y // CHUNK[1]) / str(x // CHUNK[2])
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(chunk.tobytes(order="C"))


def build_image() -> tuple[np.ndarray, np.ndarray]:
    y, x = np.mgrid[:SHAPE[1], :SHAPE[2]]
    labels = np.zeros(SHAPE[1:], dtype=np.uint32)
    central_distance = ((x - 256) / 96) ** 2 + ((y - 252) / 120) ** 2
    left_distance = ((x - 104) / 50) ** 2 + ((y - 132) / 58) ** 2
    right_distance = np.minimum(
        ((x - 410) / 55) ** 2 + ((y - 180) / 78) ** 2,
        ((x - 385) / 62) ** 2 + ((y - 235) / 55) ** 2,
    )
    labels[central_distance <= 1] = 1
    labels[left_distance <= 1] = 2
    labels[right_distance <= 1] = 3

    rng = np.random.default_rng(1847)
    image = np.clip(14 + rng.normal(0, 2.5, labels.shape), 0, 255)
    for object_id, distance in ((1, central_distance), (2, left_distance), (3, right_distance)):
        inside = labels == object_id
        texture = 8 * np.sin(x / 13 + object_id) + 6 * np.cos(y / 17 - object_id)
        image[inside] = 142 + texture[inside]
        membrane = inside & (distance >= 0.84)
        image[membrane] = 232 + 10 * np.sin((x[membrane] + y[membrane]) / 9)
    # Dark nuclei make the objects look like microscopy cells while the ground truth remains the
    # complete cell body. The recommended positive point deliberately lands in cytoplasm.
    nuclei = (
        (((x - 266) / 35) ** 2 + ((y - 268) / 42) ** 2 <= 1)
        | (((x - 108) / 18) ** 2 + ((y - 137) / 22) ** 2 <= 1)
        | (((x - 405) / 20) ** 2 + ((y - 205) / 29) ** 2 <= 1)
    )
    image[nuclei] = 48 + 5 * np.sin(x[nuclei] / 5)
    return np.rint(np.clip(image, 0, 255)).astype(np.uint8)[None, ...], labels[None, ...]


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, default=Path("test-data/sam-ground-truth.ome.zarr"))
    args = parser.parse_args()
    output = args.output.resolve()
    if output.exists():
        shutil.rmtree(output)
    image, labels = build_image()
    axes = [
        {"name": "z", "type": "space", "unit": "micrometer"},
        {"name": "y", "type": "space", "unit": "micrometer"},
        {"name": "x", "type": "space", "unit": "micrometer"},
    ]
    multiscale = [{
        "version": "0.5",
        "name": "synthetic SAM cells",
        "axes": axes,
        "datasets": [{"path": "0", "coordinateTransformations": [{"type": "scale", "scale": [1.0, 0.5, 0.5]}]}],
    }]
    write_group(output, {"ome": {
        "version": "0.5",
        "multiscales": multiscale,
        "omero": {"rdefs": {"defaultZ": 0, "model": "greyscale"}, "channels": [{
            "active": True,
            "label": "synthetic cells",
            "color": "FFFFFF",
            "window": {"start": 0, "end": 255, "min": 0, "max": 255},
        }]},
    }})
    write_array(output / "0", image)
    write_group(output / "labels", {})
    write_group(output / "labels" / "sam-ground-truth", {
        "ome": {"version": "0.5", "multiscales": multiscale},
        "image-label": {"version": "0.5", "source": {"image": "../../"}},
    })
    write_array(output / "labels" / "sam-ground-truth" / "0", labels)
    (output / "README.md").write_text(
        "# Synthetic SAM ground-truth image\n\n"
        "A deterministic 512×512 single-plane microscopy-style image with three exact instance "
        "labels. In ROZT, target the large central cell with work area `[96, 72, 416, 432]`, "
        "box `[150, 125, 363, 380]`, and positive point `(256, 185)`. The reference label is "
        "`sam-ground-truth`, ID 1. Regenerate with "
        "`python3 scripts/prepare_sam_ground_truth_fixture.py`.\n"
    )
    print(output)


if __name__ == "__main__":
    main()
