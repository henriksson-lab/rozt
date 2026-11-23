#!/usr/bin/env python3
"""Split a flat-chain pair stack into lower/upper OME-Zarr layers and add a test B-spline field.

Usage:
  python3 make_test_pair.py SOURCE.ome.zarr OUTPUT_DIR [--spacing-um 8000] [--amplitude-um 200]

Writes OUTPUT_DIR/{lower,upper}.ome.zarr. Both keep the source's physical frame and, by default,
its full voxel grid with the other piece zeroed (--cropped stores only each piece's z range and
offsets the upper translation by nA voxels), so with identity placement they overlay exactly like
the original stack. The upper layer receives `bspline_displacement_v1.json` (a smooth,
non-trivial test field) unless --no-field is given. Pyramid levels are produced like the source
(decimation by 2 with the source's translation convention).
"""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path

import numpy as np
import zarr

import bspline_v1


def write_layer(out: Path, level0: np.ndarray, attrs: dict, z_offset_vox: int, name: str):
    ms = attrs["ome"]["multiscales"][0]
    scale0 = ms["datasets"][0]["coordinateTransformations"][0]["scale"]
    trans0 = ms["datasets"][0]["coordinateTransformations"][1]["translation"]
    su = scale0[2]
    root = zarr.open_group(str(out), mode="w", zarr_format=3)
    levels = [level0]
    for _ in range(len(ms["datasets"]) - 1):
        levels.append(levels[-1][:, ::2, ::2, ::2])
    datasets = []
    for k, a in enumerate(levels):
        root.create_array(str(k), data=a[None], chunks=(1, 1, 32, 128, 128),
                          dimension_names=["t", "c", "z", "y", "x"])
        f = 2 ** k
        datasets.append(dict(path=str(k), coordinateTransformations=[
            dict(type="scale", scale=[1.0, 1.0, su * f, scale0[3] * f, scale0[4] * f]),
            dict(type="translation", translation=[
                0.0, 0.0,
                trans0[2] + z_offset_vox * su + su * (f - 1) / 2,
                trans0[3] + scale0[3] * (f - 1) / 2,
                trans0[4] + scale0[4] * (f - 1) / 2])]))
    ome = json.loads(json.dumps(attrs["ome"]))
    ome["multiscales"][0]["datasets"] = datasets
    ome["multiscales"][0]["name"] = name
    root.attrs["ome"] = ome
    return dict(scale=[scale0[4], scale0[3], su],
                translation=[trans0[4], trans0[3], trans0[2] + z_offset_vox * su],
                shape_zyx=list(level0.shape[1:]))


def test_field(shape_zyx, scale_xyz, trans_xyz, spacing, amplitude):
    nz, ny, nx = shape_zyx
    x0, y0 = trans_xyz[0], trans_xyz[1]
    x1, y1 = x0 + (nx - 1) * scale_xyz[0], y0 + (ny - 1) * scale_xyz[1]
    gx = int(math.ceil((x1 - x0) / spacing)) + 3
    gy = int(math.ceil((y1 - y0) / spacing)) + 3
    origin = [x0 - spacing, y0 - spacing]
    j = np.arange(gx)[None, :]
    i = np.arange(gy)[:, None]
    # Smooth but deliberately asymmetric: a shear wave in x and a rotation-like swirl in y.
    dx = amplitude * np.sin(2 * np.pi * (i / max(gy - 1, 1)) * 1.3 + 0.4) * np.cos(np.pi * j / max(gx - 1, 1))
    dy = 0.75 * amplitude * np.sin(2 * np.pi * (j / max(gx - 1, 1)) * 0.9 + 1.1) * np.cos(0.7 * np.pi * i / max(gy - 1, 1))
    field = bspline_v1.BSplineDisplacement(origin, [spacing, spacing], np.stack([dx, dy]))
    return field


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("source")
    ap.add_argument("output")
    ap.add_argument("--spacing-um", type=float, default=8000.0)
    ap.add_argument("--amplitude-um", type=float, default=200.0)
    ap.add_argument("--no-field", action="store_true")
    ap.add_argument("--cropped", action="store_true", help="store only each piece's own z range")
    args = ap.parse_args()
    src = zarr.open_group(args.source, mode="r")
    attrs = dict(src.attrs)
    thickness = attrs["flat_chain_v2"]["thickness_mm"][0]
    pitch_mm = attrs["ome"]["multiscales"][0]["datasets"][0]["coordinateTransformations"][0]["scale"][2] / 1000.0
    na = int(round(thickness / pitch_mm)) + 1
    vol = np.asarray(src["0"][0])  # (c, z, y, x)
    out = Path(args.output)
    out.mkdir(parents=True, exist_ok=True)
    if args.cropped:
        lower = write_layer(out / "lower.ome.zarr", vol[:, :na], attrs, 0, "lower piece (z < nA)")
        upper = write_layer(out / "upper.ome.zarr", vol[:, na:], attrs, na, "upper piece (z >= nA)")
    else:
        # Full stack extent with the other piece zeroed: both layers share one voxel grid, so the
        # default ROZT view frames both pieces and every orthogonal pane crosses the interface.
        low = vol.copy()
        low[:, na:] = 0
        high = vol.copy()
        high[:, :na] = 0
        lower = write_layer(out / "lower.ome.zarr", low, attrs, 0, "lower piece (z < nA), full extent")
        upper = write_layer(out / "upper.ome.zarr", high, attrs, 0, "upper piece (z >= nA), full extent")
    info = dict(source=str(Path(args.source).resolve()), nA=na, lower=lower, upper=upper)
    if not args.no_field:
        field = test_field(upper["shape_zyx"], upper["scale"], upper["translation"],
                           args.spacing_um, args.amplitude_um)
        doc = field.to_json(note="synthetic ROZT acceptance field; not a fit")
        (out / "upper.ome.zarr" / "bspline_displacement_v1.json").write_text(json.dumps(doc, indent=1))
        info["field"] = dict(shape=list(field.shape), origin_um=field.origin.tolist(),
                             max_abs_ctrl_um=np.abs(field.ctrl).max(axis=(1, 2)).tolist())
    (out / "README.json").write_text(json.dumps(info, indent=1))
    print(json.dumps(info, indent=1))


if __name__ == "__main__":
    main()
