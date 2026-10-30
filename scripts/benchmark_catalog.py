#!/usr/bin/env python3
"""Inventory every ROZT dataset and probe representative storage/layout classes.

This is a regression battery, not a production client. It deliberately opens every image
descriptor concurrently (bounded), reports every failure, then runs the XY/XZ/YZ full-workset
probe for the slowest member of each distinct dimensionality/dtype/chunk/pyramid class.
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import json
import time
import urllib.parse
import urllib.request

from benchmark_plane_chunks import benchmark_dataset


def get_json(url: str) -> tuple[dict, float]:
    started = time.perf_counter()
    with urllib.request.urlopen(url, timeout=120) as response:
        value = json.load(response)
    return value, (time.perf_counter() - started) * 1_000


def descriptor(origin: str, dataset: str) -> dict:
    encoded = urllib.parse.quote(dataset, safe="")
    value, elapsed = get_json(f"{origin}/v1/datasets/{encoded}/image")
    layer = value["layers"][0]
    storage = layer["storage"]
    return {
        "dataset": dataset,
        "descriptorMs": elapsed,
        "shapeXyz": value["voxelShapeXyz"],
        "dtype": storage["dtype"],
        "levels": storage["levels"],
        "chunkZyx": storage["level0ChunkZyx"],
        "channels": storage["channels"],
        "threeDError": storage.get("threeDError"),
        "twoDError": storage.get("twoDError"),
    }


def storage_class(item: dict) -> tuple:
    return (
        "2d" if item["shapeXyz"][2] == 1 else "3d",
        item["dtype"],
        tuple(item["chunkZyx"]),
        item["levels"],
        item["channels"],
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="http://127.0.0.1:9876")
    parser.add_argument("--workers", type=int, default=8)
    parser.add_argument("--plane-representatives", type=int, default=16)
    parser.add_argument("--width", type=int, default=700)
    parser.add_argument("--height", type=int, default=500)
    parser.add_argument("--output")
    arguments = parser.parse_args()
    origin = arguments.url.rstrip("/")
    catalog, catalog_ms = get_json(f"{origin}/v1/datasets")
    names = catalog["datasets"]
    successes: list[dict] = []
    failures: list[dict] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=arguments.workers) as pool:
        pending = {pool.submit(descriptor, origin, name): name for name in names}
        for future in concurrent.futures.as_completed(pending):
            name = pending[future]
            try:
                successes.append(future.result())
            except Exception as error:  # Keep auditing the remaining catalog.
                failures.append({"dataset": name, "error": str(error)})

    classes: dict[tuple, list[dict]] = collections.defaultdict(list)
    for item in successes:
        classes[storage_class(item)].append(item)
    representatives = [max(items, key=lambda item: item["descriptorMs"]) for items in classes.values()]
    representatives.sort(key=lambda item: item["descriptorMs"], reverse=True)
    plane_results = []
    plane_failures = []
    for item in representatives[: max(0, arguments.plane_representatives)]:
        try:
            plane_results.append(
                benchmark_dataset(origin, item["dataset"], (arguments.width, arguments.height))
            )
        except Exception as error:
            plane_failures.append({"dataset": item["dataset"], "error": str(error)})

    result = {
        "catalogMs": catalog_ms,
        "datasetCount": len(names),
        "descriptorSuccesses": len(successes),
        "descriptorFailures": sorted(failures, key=lambda item: item["dataset"]),
        "storageClassCount": len(classes),
        "storageClasses": [
            {
                "dimensionality": key[0],
                "dtype": key[1],
                "chunkZyx": key[2],
                "levels": key[3],
                "channels": key[4],
                "count": len(items),
            }
            for key, items in sorted(classes.items(), key=lambda entry: (-len(entry[1]), entry[0]))
        ],
        "slowestDescriptors": sorted(
            successes, key=lambda item: item["descriptorMs"], reverse=True
        )[:25],
        "planeResults": plane_results,
        "planeFailures": plane_failures,
    }
    rendered = json.dumps(result, indent=2, sort_keys=True)
    if arguments.output:
        with open(arguments.output, "w", encoding="utf-8") as output:
            output.write(rendered + "\n")
    print(rendered)
    return 1 if failures or plane_failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
