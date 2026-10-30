#!/usr/bin/env python3
"""Regression probe for ROZT's typed XY/XZ/YZ source-fragment path.

This deliberately exercises the same descriptor -> source plan -> binary fragment contract as the
browser. It validates payload dimensions and repeats an identical request, making accidental full
3-D transfers and browser-visible refetch regressions obvious in CI or a live deployment.
"""

from __future__ import annotations

import argparse
import json
import struct
import time
import urllib.parse
import urllib.request


PLANES = {"xy": (0, 1, 2), "xz": (0, 2, 1), "yz": (1, 2, 0)}


def request_json(url: str, body: dict | None = None) -> tuple[dict, float]:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url,
        data=data,
        headers={"Content-Type": "application/json"} if data is not None else {},
        method="POST" if data is not None else "GET",
    )
    started = time.perf_counter()
    with urllib.request.urlopen(request, timeout=120) as response:
        value = json.load(response)
    return value, (time.perf_counter() - started) * 1_000


def request_bytes(url: str, body: dict) -> tuple[bytes, float]:
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    started = time.perf_counter()
    with urllib.request.urlopen(request, timeout=120) as response:
        value = response.read()
    return value, (time.perf_counter() - started) * 1_000


def validate_rzc1(body: bytes, expected_values: list[int]) -> tuple[str, int]:
    if len(body) < 12 or body[:4] != b"RZC1":
        raise RuntimeError("source fragment has no RZC1 envelope")
    scalar = {1: ("u8", 1), 2: ("u16", 2), 3: ("u32", 4), 4: ("f32", 4)}.get(body[4])
    if scalar is None or body[5:8] != b"\0\0\0":
        raise RuntimeError("source fragment has an unsupported scalar/flags header")
    chunks = struct.unpack_from("<I", body, 8)[0]
    if chunks != len(expected_values):
        raise RuntimeError(f"source fragment contains {chunks} chunks; expected {len(expected_values)}")
    at = 12
    for index, expected in enumerate(expected_values):
        if at + 4 > len(body):
            raise RuntimeError(f"source fragment ended before chunk {index}")
        elements = struct.unpack_from("<I", body, at)[0]
        at += 4
        if elements != expected:
            raise RuntimeError(
                f"source fragment chunk {index} has {elements} values; expected {expected}"
            )
        at += elements * scalar[1]
        if at > len(body):
            raise RuntimeError(f"source fragment ended inside chunk {index}")
    if at != len(body):
        raise RuntimeError(f"source fragment has {len(body) - at} trailing bytes")
    return scalar[0], len(body)


def request_workset(url: str, base: dict, chunks: list[list[int]], expected: list[int]) -> tuple[int, float]:
    total_bytes = 0
    total_ms = 0.0
    for start in range(0, len(chunks), 16):
        body = dict(base)
        body["chunks"] = chunks[start : start + 16]
        response, elapsed = request_bytes(url, body)
        validate_rzc1(response, expected[start : start + 16])
        total_bytes += len(response)
        total_ms += elapsed
    return total_bytes, total_ms


def fit_level(
    plane: str,
    shape0: list[int],
    levels: list[list[int]],
    viewport: tuple[int, int],
    spacing: list[float],
) -> int:
    h_axis, v_axis, _ = PLANES[plane]
    extent = [shape0[h_axis] * spacing[h_axis], shape0[v_axis] * spacing[v_axis]]
    fit = min(viewport[0] / extent[0], viewport[1] / extent[1])
    required = [extent[0] * fit, extent[1] * fit]
    candidates = [
        index
        for index, shape in enumerate(levels)
        if shape[h_axis] >= required[0] and shape[v_axis] >= required[1]
    ]
    return candidates[-1] if candidates else 0


def benchmark_dataset(origin: str, dataset: str, viewport: tuple[int, int]) -> dict:
    encoded = urllib.parse.quote(dataset, safe="")
    descriptor, descriptor_ms = request_json(f"{origin}/v1/datasets/{encoded}/image")
    shape0 = descriptor["voxelShapeXyz"]
    levels = descriptor["pyramidShapesXyz"]
    spacing = descriptor["voxelSpacingXyz"]
    layer_count = len(descriptor["layers"])
    result = {
        "dataset": dataset,
        "descriptorMs": descriptor_ms,
        "shapeXyz": shape0,
        "levels": len(levels),
        "planes": {},
    }
    for plane, (h_axis, v_axis, cut_axis) in PLANES.items():
        level = fit_level(plane, shape0, levels, viewport, spacing)
        selected_levels = [
            min(level, max(0, layer.get("storage", {}).get("levels", 1) - 1))
            for layer in descriptor["layers"]
        ]
        query = urllib.parse.urlencode(
            {
                "width": viewport[0],
                "height": viewport[1],
                "levels": ",".join(map(str, selected_levels)),
                "timepoint": 0,
            }
        )
        plan, plan_ms = request_json(
            f"{origin}/v1/datasets/{encoded}/portable/source-plan?{query}"
        )
        if len(plan["layers"]) != layer_count:
            raise RuntimeError("source plan and descriptor disagree on visible image layers")
        layer = plan["layers"][0]
        dimensions = layer["dimensionsXyz"]
        chunks = layer["chunkShapeXyz"]
        cut = dimensions[cut_axis] // 2
        chunk_xyz = [dimensions[axis] // 2 // chunks[axis] for axis in range(3)]
        origin_xyz = [chunk_xyz[axis] * chunks[axis] for axis in range(3)]
        extent = [min(chunks[axis], dimensions[axis] - origin_xyz[axis]) for axis in range(3)]
        body = {
            "sourceKey": layer["sourceKey"],
            "layerId": layer["layerId"],
            "level": layer["level"],
            "sourceIndex": layer["channels"][0]["sourceIndex"],
            "timepoint": 0,
            "plane": plane,
            "cut": cut,
        }
        url = f"{origin}/v1/datasets/{encoded}/portable/source-chunks"
        one = dict(body)
        one["chunks"] = [chunk_xyz]
        first, first_ms = request_bytes(url, one)
        scalar, decoded_bytes = validate_rzc1(first, [extent[h_axis] * extent[v_axis]])
        repeated, repeated_ms = request_bytes(url, one)
        validate_rzc1(repeated, [extent[h_axis] * extent[v_axis]])

        counts = [(dimensions[axis] + chunks[axis] - 1) // chunks[axis] for axis in range(3)]
        cut_chunk = cut // chunks[cut_axis]
        workset: list[list[int]] = []
        expected: list[int] = []
        for v in range(counts[v_axis]):
            for h in range(counts[h_axis]):
                xyz = [0, 0, 0]
                xyz[h_axis] = h
                xyz[v_axis] = v
                xyz[cut_axis] = cut_chunk
                workset.append(xyz)
                h_extent = min(chunks[h_axis], dimensions[h_axis] - h * chunks[h_axis])
                v_extent = min(chunks[v_axis], dimensions[v_axis] - v * chunks[v_axis])
                expected.append(h_extent * v_extent)
        focus_chunk = [counts[h_axis] / 2, counts[v_axis] / 2]
        order = sorted(
            range(len(workset)),
            key=lambda index: (
                (workset[index][h_axis] + 0.5 - focus_chunk[0]) ** 2
                + (workset[index][v_axis] + 0.5 - focus_chunk[1]) ** 2
            ),
        )
        workset = [workset[index] for index in order]
        expected = [expected[index] for index in order]
        workset_bytes, workset_ms = request_workset(url, body, workset, expected)
        repeated_workset_bytes, repeated_workset_ms = request_workset(url, body, workset, expected)
        if repeated_workset_bytes != workset_bytes:
            raise RuntimeError("identical worksets produced different binary sizes")
        result["planes"][plane] = {
            "level": level,
            "chunkXyz": chunk_xyz,
            "cut": cut,
            "scalar": scalar,
            "decodedBytes": decoded_bytes,
            "planMs": plan_ms,
            "firstMs": first_ms,
            "repeatMs": repeated_ms,
            "worksetChunks": len(workset),
            "worksetBatches": (len(workset) + 15) // 16,
            "worksetBytes": workset_bytes,
            "worksetMs": workset_ms,
            "repeatWorksetMs": repeated_workset_ms,
        }
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="http://127.0.0.1:9876")
    parser.add_argument("--width", type=int, default=700)
    parser.add_argument("--height", type=int, default=500)
    parser.add_argument("dataset", nargs="+")
    arguments = parser.parse_args()
    origin = arguments.url.rstrip("/")
    results = [
        benchmark_dataset(origin, dataset, (arguments.width, arguments.height))
        for dataset in arguments.dataset
    ]
    print(json.dumps(results, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
