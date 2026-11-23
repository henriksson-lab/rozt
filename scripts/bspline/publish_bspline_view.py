#!/usr/bin/env python3
"""Publish a two-layer ROZT shared view (reference + B-spline displaced instance).

  python3 publish_bspline_view.py --origin http://127.0.0.1:9877 \
      --primary flatstack_v4_15b_16b-lower --instance flatstack_v4_15b_16b-upper \
      [--field edited.json] [--cut-z 60] [--zoom 1.5] [--bookmark "Default view"]

`--primary`/`--instance` accept dataset IDs or catalog names. Without `--field` the instance's
dataset sidecar (`bspline_displacement_v1.json`) is used when the view is opened. With
`--bookmark NAME` a personal bookmark (owner `guest`) is created instead of an immutable share;
a bookmark named `Default view` opens automatically for that dataset.

Read the user's edits back with `fetch_edits.py` or `GET /v1/datasets/{primary}/deformations`.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import urllib.parse
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from bspline_browser_acceptance import http, q, shared_view  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    parser.add_argument("--primary", required=True)
    parser.add_argument("--instance", required=True)
    parser.add_argument("--field")
    parser.add_argument("--cut-z", type=int)
    parser.add_argument("--zoom", type=float, default=1.0)
    parser.add_argument("--hide-primary", action="store_true")
    parser.add_argument("--bookmark")
    parser.add_argument("--instance-color", action="append", default=[], metavar="LABEL=RRGGBB",
                        help="colour of a channel of the displaced layer, e.g. C2=ffffff (repeatable)")
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    primary = next(layer for layer in http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/channels")
                   if layer["layerId"] == 0)
    instance = http(origin, "GET", f"/v1/datasets/{q(arguments.instance)}/channels")[0]["datasetId"]
    shape = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/image")["voxelShapeXyz"]
    z = arguments.cut_z + 0.5 if arguments.cut_z is not None else shape[2] / 2
    focus = [shape[0] / 2, shape[1] / 2, z]
    colors = {k: [int(v[i:i + 2], 16) for i in (0, 2, 4)]
              for k, v in (c.split("=", 1) for c in arguments.instance_color)}
    field = json.loads(pathlib.Path(arguments.field).read_text()) if arguments.field else None
    if arguments.bookmark:
        token = shared_view(origin, primary, instance, primary_visible=not arguments.hide_primary,
                            focus=focus, field=field, zoom=arguments.zoom, instance_colors=colors)
        snapshot = http(origin, "GET", f"/v1/shared-views/{q(token)}")["snapshot"]
        # The viewer lists bookmarks under the dataset's catalog route name (its legacy name
        # when one exists), not under the canonical ID.
        catalog = http(origin, "GET", "/v1/datasets")
        record = next((r for r in catalog.get("records", []) if r["id"] == primary["datasetId"]), {})
        route = (record.get("legacyNames") or [primary["datasetId"]])[0]
        reply = http(origin, "POST", f"/v1/datasets/{q(route)}/bookmarks",
                     {"name": arguments.bookmark, "snapshot": snapshot})
        print(json.dumps({"bookmark": reply.get("id"), "name": arguments.bookmark,
                          "url": f"{origin}/?dataset={urllib.parse.quote(primary['datasetId'])}"}))
        return 0
    token = shared_view(origin, primary, instance, primary_visible=not arguments.hide_primary,
                        focus=focus, field=field, zoom=arguments.zoom, instance_colors=colors)
    print(json.dumps({"sharedView": token, "url": f"{origin}/?sharedView={token}",
                      "primary": primary["datasetId"], "instance": instance}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
