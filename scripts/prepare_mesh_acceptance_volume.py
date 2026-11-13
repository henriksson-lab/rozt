#!/usr/bin/env python3
"""Prepare a compact real-data OME-Zarr level for polygon-mesh browser acceptance."""

import json
import pathlib
import shutil
import sys


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("usage: prepare_mesh_acceptance_volume.py INPUT.ome.zarr OUTPUT.ome.zarr")
    source = pathlib.Path(sys.argv[1])
    output = pathlib.Path(sys.argv[2])
    if output.exists():
        raise SystemExit(f"refusing to overwrite {output}")
    root = json.loads((source / "zarr.json").read_text())
    multiscales = root["attributes"]["ome"]["multiscales"]
    if len(multiscales) != 1 or not multiscales[0]["datasets"]:
        raise SystemExit("expected one non-empty OME multiscale")
    coarsest = multiscales[0]["datasets"][-1]
    source_level = source / coarsest["path"]
    output.mkdir(parents=True)
    shutil.copytree(source_level, output / "0")
    multiscales[0]["datasets"] = [{"path": "0", "coordinateTransformations": coarsest["coordinateTransformations"]}]
    multiscales[0].setdefault("metadata", {})["roztAcceptanceSource"] = str(source)
    (output / "zarr.json").write_text(json.dumps(root, indent=2))
    print(json.dumps({"source": str(source), "sourceLevel": coarsest["path"], "output": str(output)}))


if __name__ == "__main__":
    main()
