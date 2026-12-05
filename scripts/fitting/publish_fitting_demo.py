#!/usr/bin/env python3
"""Publish a ROZT fitting (rozt.fitting/1) with a link set and arrangements, and a shared view that shows it.

  python3 scripts/fitting/publish_fitting_demo.py --origin http://127.0.0.1:9876 \
      --layer ahlgren-stitched-whole_organ_review_v1-wolauto1_10a \
      --layer ahlgren-stitched-whole_organ_review_v1-wolauto1_10b [--fitting demo-links-10ab] [--links 40]

  python3 scripts/fitting/publish_fitting_demo.py --origin ... --fitting demo-links-10ab --read-user

The first layer becomes the view's reference image (instance `primary`); the others are added as instances
`m1`, `m2`, ... Synthetic links join tissue voxels of the first layer to the nearest tissue voxels of the second
(brightest channel above 300 at the coarsest pyramid level, when numpy and zarr are importable; else a fixed
pattern). The fitting holds
three arrangements ("assembled": the layers' own positions, "overview": side by side, "flipped": the second layer
turned 180 degrees about z), so the link lengths show how well each arrangement agrees with the links.

`--read-user` prints the arrangements users saved from the Fitting ribbon (their hand poses).
Only the Python standard library is required.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
import urllib.parse
import urllib.request
from typing import Any


def http(origin: str, method: str, path: str, body: Any = None) -> Any:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(origin + path, data=data, method=method,
                                     headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            text = response.read()
    except urllib.error.HTTPError as error:
        raise SystemExit(f"{method} {path}: {error.code} {error.read().decode(errors='replace')}")
    return json.loads(text) if text else None


def q(value: str) -> str:
    return urllib.parse.quote(value, safe="")


def layer_info(origin: str, name: str) -> dict[str, Any]:
    """Dataset ID, revision, calibration, shape and channels of a dataset (catalog name or ID)."""
    layer = http(origin, "GET", f"/v1/datasets/{q(name)}/channels")[0]
    shape_zyx = (layer.get("storage") or {}).get("level0ShapeZyx")
    root = None
    record = next((r for r in http(origin, "GET", "/v1/datasets").get("records", [])
                   if r["id"] == layer["datasetId"]), None)
    return {"layer": layer, "shape_xyz": shape_zyx[::-1] if shape_zyx else [1, 1, 1], "record": record, "root": root}


def tissue_points(path: str | None, threshold: float) -> list[tuple[float, float, float]] | None:
    """Level-0 voxel coordinates (x, y, z) of tissue voxels of the coarsest level, or None."""
    try:
        import numpy as np  # noqa: PLC0415
        import zarr  # noqa: PLC0415
    except ImportError:
        return None
    if not path:
        return None
    group = zarr.open_group(path, mode="r")
    datasets = group.attrs["ome"]["multiscales"][0]["datasets"]
    coarse = datasets[-1]
    factor = [c / f for c, f in zip(coarse["coordinateTransformations"][0]["scale"][2:][::-1],
                                    datasets[0]["coordinateTransformations"][0]["scale"][2:][::-1])]
    values = np.asarray(group[coarse["path"]][0]).max(axis=0)  # brightest channel
    z, y, x = np.nonzero(values > threshold)
    return [((xi + 0.5) * factor[0] - 0.5, (yi + 0.5) * factor[1] - 0.5, (zi + 0.5) * factor[2] - 0.5)
            for xi, yi, zi in zip(x, y, z)]


def physical(info: dict[str, Any], voxel: tuple[float, float, float]) -> list[float]:
    t = info["layer"]["sourceTransform"]
    return [t["translation"][d] + voxel[d] * t["scale"][d] for d in range(3)]


def dataset_path(info: dict[str, Any], roots: dict[str, str]) -> str | None:
    if info.get("path"):
        return info["path"]
    record = info["record"] or {}
    source = record.get("sourceId")
    if source in roots:
        return roots[source] + "/" + "/".join(record.get("logicalPath", [])) + ".ome.zarr"
    return None


def synthetic_links(a: dict[str, Any], b: dict[str, Any], count: int, roots: dict[str, str]) -> list[dict[str, Any]]:
    pa = tissue_points(dataset_path(a, roots), 300.0)
    pb = tissue_points(dataset_path(b, roots), 300.0)
    links = []
    if pa and pb:
        # Tissue of `a` nearest to `b` (the shared cut wall), each joined to its nearest `b` voxel.
        def nearest(p, points):
            return min(points, key=lambda r: sum((p[d] - r[d]) ** 2 for d in range(3)))
        pairs = sorted(((p, nearest(p, pb)) for p in pa[:: max(1, len(pa) // 400)]),
                       key=lambda pq: sum((pq[0][d] - pq[1][d]) ** 2 for d in range(3)))
        for i, (p, r) in enumerate(pairs[:count]):
            # A little deterministic jitter, so link lengths differ like real matches do.
            r = (r[0] + 1.5 * math.sin(1.7 * i), r[1] + 1.5 * math.cos(2.3 * i), r[2] + 0.8 * math.sin(0.9 * i))
            distance = math.dist(p, r)
            score = round(max(0.05, 1.0 - distance / 20.0) * (0.75 + 0.25 * math.cos(i)), 3)
            links.append((p, r, score))
    else:
        cx, cy, cz = (s / 2 for s in a["shape_xyz"])
        for i in range(count):
            angle = 2 * math.pi * i / count
            p = (cx + 40 * math.cos(angle), cy + 40 * math.sin(angle), cz)
            links.append((p, (p[0] + 2, p[1], p[2]), round(0.3 + 0.7 * (i % 7) / 6, 3)))
    out = []
    for i, (p, r, score) in enumerate(links):
        out.append({
            "id": f"E{i + 1}",
            "a": {"member": "m0", "point": physical(a, p)},
            "b": {"member": "m1", "point": physical(b, r)},
            "score": score,
            "category": "confident" if score >= 0.5 else "candidate",
            "label": f"E{i + 1} {a['layer']['name']} - {b['layer']['name']} p={score}",
            "metadata": {"synthetic": True, "voxelA": [round(v, 1) for v in p], "voxelB": [round(v, 1) for v in r]},
        })
    return out


def quaternion_z(degrees: float) -> list[float]:
    h = math.radians(degrees) / 2
    return [0.0, 0.0, math.sin(h), math.cos(h)]


def rotate_about(q: list[float], pivot: list[float]) -> dict[str, Any]:
    """Placement rotating by `q` (about z here) around `pivot`: t = pivot - R pivot."""
    x, y, z, w = q
    r = [[1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
         [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
         [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]]
    rp = [sum(r[i][j] * pivot[j] for j in range(3)) for i in range(3)]
    return {"rotationXyzw": q, "translationXyz": [pivot[i] - rp[i] for i in range(3)]}


def shared_view(origin: str, infos: list[dict[str, Any]], fitting: str, link_set: str,
                focus: list[float]) -> str:
    identity = {"rotationXyzw": [0, 0, 0, 1], "translationXyz": [0, 0, 0]}
    primary = infos[0]["layer"]
    instances = []
    layers = []
    for i, info in enumerate(infos):
        layer = info["layer"]
        instance = "primary" if i == 0 else f"m{i}"
        instances.append({"instanceId": instance, "datasetId": layer["datasetId"], "sourceRevision": layer["sourceRevision"],
                          "visible": True, "translationXyz": layer["transform"]["translation"], "placement": identity})
        layers.append({"stableKey": f"image:{instance}", "kind": "image", "visible": True, "opacity": 1.0})
    snapshot = {
        "schemaVersion": 2,
        "scene": {"camera": {"orientation": [0, 0, 0, 1], "focusXyz": focus, "zoom": 1.0, "projection": "orthographic"},
                  "timepoint": 0, "layers": layers, "slicesXyz": focus, "channels": []},
        "workspace": {"panePreset": {"id": "pane.volume-review", "version": 1, "settings": {"viewMode": "grid"}},
                      "zoom2d": [1.0, 1.0, 1.0]},
        "imageInstances": instances,
        # The fitting and how its links are shown: the given link set, coloured by score, wider for stronger links.
        "fittings": [{"id": fitting, "activeArrangement": "assembled",
                      "linkSets": [{"id": link_set, "visible": True}],
                      "style": {"colorBy": "score", "widthBy": "score", "width": 2.5, "show3d": True}}],
    }
    reply = http(origin, "POST", f"/v1/datasets/{q(primary['datasetId'])}/shared-views", {"snapshot": snapshot})
    return reply["token"]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--origin", default="http://127.0.0.1:9876")
    parser.add_argument("--layer", action="append", default=[], help="dataset catalog name or ID (repeat; first is the reference)")
    parser.add_argument("--fitting", default="demo-links-10ab")
    parser.add_argument("--links", type=int, default=40)
    parser.add_argument("--source-root", action="append", default=["teresa=/husky/otherdataset/teresa"],
                        metavar="SOURCE=DIR", help="catalog source directory, to read tissue voxels for the synthetic links")
    parser.add_argument("--layer-path", action="append", default=[],
                        help="OME-Zarr directory of each --layer, in order (default: from the catalog source)")
    parser.add_argument("--search", help="search-status source ID to link the fitting to (optional)")
    parser.add_argument("--read-user", action="store_true", help="print the arrangements users saved, then exit")
    args = parser.parse_args()
    origin = args.origin.rstrip("/")
    if args.read_user:
        reply = http(origin, "GET", f"/v1/fittings/{q(args.fitting)}/arrangements?author=user")
        print(json.dumps(reply, indent=1))
        return 0
    if len(args.layer) < 2:
        parser.error("give at least two --layer")
    roots = dict(r.split("=", 1) for r in args.source_root)
    infos = [layer_info(origin, name) for name in args.layer]
    for info, path in zip(infos, args.layer_path):
        info["path"] = path
    members = [{"id": f"m{i}", "datasetId": info["layer"]["datasetId"],
                "instanceId": "primary" if i == 0 else f"m{i}",
                "label": info["layer"]["name"], "role": "piece", "group": "row 1", "order": i}
               for i, info in enumerate(infos)]
    links = synthetic_links(infos[0], infos[1], args.links, roots)
    # Arrangement placements are image instance placements (shared physical frame, the data's unit).
    t = infos[1]["layer"]["sourceTransform"]
    size = [infos[1]["shape_xyz"][d] * t["scale"][d] for d in range(3)]
    centre = [t["translation"][d] + 0.5 * size[d] for d in range(3)]
    identity = {"rotationXyzw": [0, 0, 0, 1], "translationXyz": [0, 0, 0]}
    fitting = {
        "schema": "rozt.fitting/1",
        "id": args.fitting,
        "title": "Demo: synthetic links between " + " and ".join(i["layer"]["name"] for i in infos[:2]),
        "members": members,
        "arrangements": [
            {"id": "assembled", "label": "Assembled", "kind": "best", "score": 0.9,
             "placements": [{"member": m["id"], "placement": identity} for m in members]},
            {"id": "overview", "label": "Side by side", "kind": "overview",
             "placements": [{"member": "m0", "placement": identity},
                            {"member": "m1", "placement": {"rotationXyzw": [0, 0, 0, 1],
                                                           "translationXyz": [0.6 * size[0], 0, 0]}}]},
            {"id": "flipped", "label": "Flipped", "kind": "alternative", "score": 0.2,
             "placements": [{"member": "m0", "placement": identity},
                            {"member": "m1", "placement": rotate_about(quaternion_z(180), centre)}]},
        ],
        "linkSets": [{
            "id": "evidence", "label": "Synthetic evidence", "frame": "physical", "scoreLabel": "p",
            "scoreRange": [0, 1],
            "categories": [{"id": "confident", "color": [80, 220, 120]},
                           {"id": "candidate", "color": [170, 170, 170], "dashed": True}],
            "links": links,
            "metadata": {"generator": "scripts/fitting/publish_fitting_demo.py"},
        }],
        "metadata": {"demo": True},
    }
    if args.search:
        fitting["search"] = {"source": args.search}
        fitting["questions"] = [{"question": "demo-q1", "alternatives": [
            {"alternative": "A", "arrangement": "assembled"}, {"alternative": "B", "arrangement": "flipped"}]}]
    receipt = http(origin, "PUT", f"/v1/fittings/{q(args.fitting)}", fitting)
    # Open the view centred on the links (reference voxels; the reference image shows member m0 unmoved).
    t0 = infos[0]["layer"]["sourceTransform"]
    ends = [link["a"]["point"] for link in links]
    focus = [sum((p[d] - t0["translation"][d]) / t0["scale"][d] for p in ends) / len(ends) + 0.5 for d in range(3)]
    token = shared_view(origin, infos, args.fitting, "evidence", focus)
    # Record the view the fitting opens in (question links on the Searches page use it), guarded by the revision.
    fitting["view"] = token
    receipt = http(origin, "PUT", f"/v1/fittings/{q(args.fitting)}?expectedRevision={receipt['revision']}", fitting)
    print(json.dumps({"fitting": args.fitting, "revision": receipt["revision"], "links": len(links),
                      "sharedView": token, "url": f"{origin}/?sharedView={token}"}, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
