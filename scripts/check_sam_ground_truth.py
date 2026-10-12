#!/usr/bin/env python3
"""Exercise ROZT's durable work-area and real SAM preview endpoints on the synthetic fixture."""

from __future__ import annotations

import argparse
import json
import struct
import urllib.error
import urllib.request

import numpy as np


def request(url: str, method: str = "GET", body: object | None = None) -> bytes:
    data = None if body is None else json.dumps(body).encode()
    headers = {} if data is None else {"content-type": "application/json"}
    try:
        with urllib.request.urlopen(urllib.request.Request(url, data=data, headers=headers, method=method), timeout=180) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{method} {url}: HTTP {error.code}: {error.read().decode(errors='replace')}") from error


def decode_preview(data: bytes) -> tuple[dict[str, object], dict[int, tuple[np.ndarray, tuple[float, ...]]]]:
    if data[:8] != b"RZTSAM01":
        raise RuntimeError("server did not return a ROZT SAM preview")
    json_length, mask_count = struct.unpack_from("<II", data, 8)
    cursor = 16
    metadata = json.loads(data[cursor:cursor + json_length])
    cursor += json_length
    masks = {}
    for _ in range(mask_count):
        candidate, width, height = struct.unpack_from("<III", data, cursor)
        cursor += 12
        geometry = struct.unpack_from("<dddd", data, cursor)
        cursor += 32
        packed_length, = struct.unpack_from("<I", data, cursor)
        cursor += 4
        packed = np.frombuffer(data[cursor:cursor + packed_length], dtype=np.uint8)
        cursor += packed_length
        bits = np.unpackbits(packed, bitorder="little")[:width * height]
        masks[candidate] = (bits.reshape(height, width).astype(bool), geometry)
    if cursor != len(data):
        raise RuntimeError("SAM preview has trailing bytes")
    return metadata, masks


def central_ground_truth(mask_shape: tuple[int, int], geometry: tuple[float, ...]) -> np.ndarray:
    height, width = mask_shape
    origin_x, origin_y, extent_x, extent_y = geometry
    xs = origin_x + (np.arange(width) + 0.5) * extent_x / width
    ys = origin_y + (np.arange(height) + 0.5) * extent_y / height
    x, y = np.meshgrid(xs, ys)
    return ((x - 256) / 96) ** 2 + ((y - 252) / 120) ** 2 <= 1


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9876")
    parser.add_argument("--dataset", default="sam-ground-truth")
    parser.add_argument("--minimum-iou", type=float, default=0.55)
    parser.add_argument("--prompt-mode", choices=("points", "box", "both"), default="points")
    parser.add_argument("--accept-result", help="also publish the best candidate under this label name")
    args = parser.parse_args()
    dataset_base = f"{args.origin}/v1/datasets/{args.dataset}"
    base = f"{dataset_base}/sam"
    layers = json.loads(request(f"{dataset_base}/channels"))
    recipe_channels = [{
        "layerId": layer["layerId"],
        "sourceIndex": channel["sourceIndex"],
        "enabled": layer["visible"] and channel["enabled"],
        "colorSrgb": channel["colorSrgb"],
        "window": [channel["windowStart"], channel["windowEnd"]],
        "opacity": channel["opacity"],
    } for layer in layers for channel in layer["channels"]]
    created = json.loads(request(f"{base}/work-areas", "POST", {
        "name": "automated ground-truth check",
        "timepoint": 0,
        "z": 0,
        "bounds": [96, 72, 416, 432],
        "imageRecipe": {"revision": 0, "channels": recipe_channels},
    }))
    area_id = created["id"]
    try:
        prompts = created["prompts"]
        point_prompts = [
            {"xy": [256.0, 185.0], "positive": True},
            {"xy": [104.0, 132.0], "positive": False},
            {"xy": [405.0, 205.0], "positive": False},
        ]
        prompts.update({
            "revision": 1,
            "points": point_prompts if args.prompt_mode != "box" else [],
            "boxes": ([{"minXy": [150.0, 125.0], "maxXy": [363.0, 380.0]}]
                      if args.prompt_mode != "points" else []),
        })
        saved = json.loads(request(f"{base}/work-areas/{area_id}", "PATCH", {
            "expectedRevision": created["revision"],
            "name": created["name"],
            "imageRecipe": created["imageRecipe"],
            "prompts": prompts,
        }))
        wire_prompts = saved["prompts"]
        preview_data = request(f"{base}/preview", "POST", {
            "prompts": wire_prompts,
            "imageRecipeRevision": saved["imageRecipe"]["revision"],
            "workAreaId": area_id,
        })
        metadata, masks = decode_preview(preview_data)
        scores = {item["candidate"]: item["score"] for item in metadata["candidates"]}
        results = []
        for candidate, (prediction, geometry) in masks.items():
            truth = central_ground_truth(prediction.shape, geometry)
            union = np.count_nonzero(prediction | truth)
            iou = np.count_nonzero(prediction & truth) / union if union else 0.0
            results.append((iou, candidate, scores.get(candidate, 0.0), int(prediction.sum())))
        results.sort(reverse=True)
        if not results:
            raise RuntimeError("SAM returned no raster masks")
        selected = metadata["selectedCandidate"]
        selected_result = next((result for result in results if result[1] == selected), None)
        if selected_result is None:
            raise RuntimeError(f"selected candidate {selected} has no raster mask")
        print(f"predictor={metadata['predictor']} promptMode={args.prompt_mode} selected={selected}")
        for iou, candidate, score, pixels in sorted(results, key=lambda result: result[1]):
            marker = " selected" if candidate == selected else ""
            print(f"candidate={candidate} score={score:.3f} pixels={pixels} IoU={iou:.3f}{marker}")
        selected_iou, candidate, score, pixels = selected_result
        if selected_iou < args.minimum_iou:
            raise RuntimeError(
                f"UI-selected candidate IoU {selected_iou:.3f} is below {args.minimum_iou:.3f}"
            )
        if args.accept_result:
            accepted = json.loads(request(f"{base}/accept", "POST", {
                "preview": {
                    "prompts": wire_prompts,
                    "imageRecipeRevision": saved["imageRecipe"]["revision"],
                    "workAreaId": area_id,
                },
                "candidate": candidate,
                "resultName": args.accept_result,
                "mode": "newResult",
            }))
            if accepted["foregroundVoxels"] <= 0:
                raise RuntimeError("accepted SAM result was empty")
            print(f"accepted={accepted['resultName']} foregroundVoxels={accepted['foregroundVoxels']}")
    finally:
        request(f"{base}/work-areas/{area_id}", "DELETE")


if __name__ == "__main__":
    main()
