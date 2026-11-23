#!/usr/bin/env python3
"""Read the user's edited B-spline control grids back from ROZT.

  python3 fetch_edits.py --origin http://127.0.0.1:9877 --primary flatstack_v4_15b_16b-lower \
      --out edits/
  python3 fetch_edits.py --origin ... --shared-view sv_0123... --out edits/

Writes one `<instance>.bspline_displacement_v1.json` per displaced layer (the interchange
document plus a `rozt` provenance block) and prints a summary. Sources:

* `--primary`: the durable `saved` records of `GET /v1/datasets/{primary}/deformations` (the last
  committed edit of every instance in views whose reference image is `primary`, independent of
  which browser made it);
* `--shared-view`: the frozen `imageInstances[*].deformation` of a shared view.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from bspline_browser_acceptance import http, q  # noqa: E402
import bspline_v1  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--primary")
    source.add_argument("--shared-view")
    parser.add_argument("--out", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    out = pathlib.Path(arguments.out)
    out.mkdir(parents=True, exist_ok=True)
    documents = []
    if arguments.primary:
        reply = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")
        for record in reply["saved"]:
            layer = record["layer"]
            if not layer.get("deformation"):
                continue
            field = dict(layer["deformation"]["field"])
            field["rozt"] = {"instanceId": layer["instanceId"], "datasetId": layer["datasetId"],
                             "sourcePath": layer["sourcePath"],
                             "revision": layer["deformation"]["revision"],
                             "origin": layer["deformation"]["origin"],
                             "placement": layer.get("placement"),
                             "savedAtMs": record["savedAtMs"], "reason": record.get("reason"),
                             "primaryDatasetId": record["primaryDatasetId"]}
            documents.append((layer["instanceId"], field))
    else:
        view = http(origin, "GET", f"/v1/shared-views/{q(arguments.shared_view)}")
        for instance in view["snapshot"]["imageInstances"]:
            if instance.get("deformation"):
                field = dict(instance["deformation"])
                field["rozt"] = {"instanceId": instance["instanceId"],
                                 "datasetId": instance["datasetId"],
                                 "sharedView": arguments.shared_view}
                documents.append((instance["instanceId"], field))
    for instance, field in documents:
        parsed = bspline_v1.BSplineDisplacement.from_json(field)  # validates the convention
        path = out / f"{instance}.bspline_displacement_v1.json"
        path.write_text(json.dumps(field, indent=1))
        print(json.dumps({"instance": instance, "path": str(path), "shape": list(parsed.shape),
                          "maxAbsCtrlUm": float(abs(parsed.ctrl).max())}))
    if not documents:
        print("no displaced layers found", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
