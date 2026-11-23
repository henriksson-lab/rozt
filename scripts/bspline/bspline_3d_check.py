#!/usr/bin/env python3
"""Real-browser check of the B-spline displacement in the server (Palace) 3D pane.

Publishes shared views of the same two-layer stack that differ only in the displaced layer's
control grid, opens each in Chrome, waits for the server's *final* volume frame and captures the
3D pane. A uniform control grid makes D constant over the grid interior, so in the default
(top-down) orthographic view the displaced layer must translate rigidly by -D: the check measures
the image shift between grids by phase correlation and requires it to scale linearly with D,
point along the displaced axis and vanish for a zero grid. An unrelated constant grid in the other
axis must move the image along that axis only.
"""

from __future__ import annotations

import argparse
import base64
import copy
import io
import json
import pathlib
import sys
import time
from typing import Any

import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
from bspline_browser_acceptance import HARDWARE_ARGS, http, q, shared_view  # noqa: E402


def uniform(field: dict[str, Any], dx: float, dy: float) -> dict[str, Any]:
    out = copy.deepcopy(field)
    ny, nx = out["shape"]
    out["ctrl_um"] = [[[dx] * nx for _ in range(ny)], [[dy] * nx for _ in range(ny)]]
    return out


def step_field(field: dict[str, Any], dx: float, column: int) -> dict[str, Any]:
    """dx on knot columns <= column, zero beyond: D_x = dx/2 exactly half way between knot
    columns `column` and `column + 1` (the cubic weights are symmetric)."""
    out = copy.deepcopy(field)
    ny, nx = out["shape"]
    out["ctrl_um"] = [[[dx if j <= column else 0.0 for j in range(nx)] for _ in range(ny)],
                      [[0.0] * nx for _ in range(ny)]]
    return out


def covering_uniform(field: dict[str, Any], dx: float, x_range: tuple[float, float]) -> dict[str, Any]:
    """A uniform field D = (dx, 0) whose grid covers `x_range` (um) with full cubic support, so D
    is exactly constant there (the sidecar grid is not constant beyond the layer's box faces)."""
    out = copy.deepcopy(field)
    spacing = out["spacing_um"][0]
    start = x_range[0] - 2 * spacing
    nx = int(np.ceil((x_range[1] + 2 * spacing - start) / spacing)) + 1
    ny = out["shape"][0]
    out["origin_um"] = [start, out["origin_um"][1]]
    out["shape"] = [ny, nx]
    out["ctrl_um"] = [[[dx] * nx for _ in range(ny)], [[0.0] * nx for _ in range(ny)]]
    return out


def level0_x_box_um(instance: dict[str, Any]) -> tuple[float, float]:
    """Physical x extent (um) of the layer's level-0 voxel box (outer faces)."""
    import zarr
    group = zarr.open_group(instance["sourcePath"], mode="r")
    level = group.attrs["ome"]["multiscales"][0]["datasets"][0]
    scale = level["coordinateTransformations"][0]["scale"][4]
    translation = level["coordinateTransformations"][1]["translation"][4]
    width = zarr.open_array(f"{instance['sourcePath']}/{level['path']}", mode="r").shape[-1]
    return translation - 0.5 * scale, translation + (width - 0.5) * scale


def tissue_mask(image: np.ndarray) -> np.ndarray:
    from scipy import ndimage
    corners = np.concatenate([image[:20, :20].ravel(), image[:20, -20:].ravel(),
                              image[-20:, :20].ravel(), image[-20:, -20:].ravel()])
    background = float(np.median(corners))
    mask = image > background + 0.3 * (image.max() - background)
    labels, count = ndimage.label(ndimage.binary_closing(mask, iterations=2))
    if not count:
        return mask
    sizes = ndimage.sum(np.ones_like(labels), labels, index=range(1, count + 1))
    return labels == (int(np.argmax(sizes)) + 1)


def tissue_x_extent_um(instance: dict[str, Any], window_start: float) -> tuple[float, float]:
    """Physical x extent (NGFF, um) of the layer's tissue projected along z and y."""
    import zarr
    root = instance["sourcePath"]
    group = zarr.open_group(root, mode="r")
    datasets = group.attrs["ome"]["multiscales"][0]["datasets"]
    level = datasets[2]
    scale = level["coordinateTransformations"][0]["scale"][4]
    translation = level["coordinateTransformations"][1]["translation"][4]
    channel = next(c["sourceIndex"] for c in instance["channels"] if c["enabled"])
    data = np.asarray(zarr.open_array(f"{root}/{level['path']}", mode="r")[0, channel])
    columns = np.nonzero((data > window_start * 2).any(axis=(0, 1)))[0]
    return translation + columns[0] * scale, translation + columns[-1] * scale


def register_projection(instance: dict[str, Any], zero: np.ndarray, px_per_um: float) -> float:
    """Screen x of physical x = 0 um (NGFF frame) in the 3D pane image."""
    import zarr
    from scipy import ndimage
    root = instance["sourcePath"]
    group = zarr.open_group(root, mode="r")
    level = group.attrs["ome"]["multiscales"][0]["datasets"][1]
    scale = level["coordinateTransformations"][0]["scale"][4]
    translation = level["coordinateTransformations"][1]["translation"][4]
    channel = next(c for c in instance["channels"] if c["enabled"])
    data = np.asarray(zarr.open_array(f"{root}/{level['path']}", mode="r")[0, channel["sourceIndex"]])
    span = max(channel["windowEnd"] - channel["windowStart"], 1.0)
    projection = np.clip((data.astype(float) - channel["windowStart"]) / span, 0, 1).sum(axis=0)
    factor = scale * px_per_um
    image = ndimage.zoom(projection, factor, order=1)
    masked = zero.copy()
    fill = float(np.median(masked))
    masked[int(masked.shape[0] * 0.6):, int(masked.shape[1] * 0.74):] = fill  # orientation gizmo
    masked[:40, -60:] = fill  # pane menu
    masked[-40:, :60] = fill  # pane label
    padded = np.zeros_like(masked)
    h = min(image.shape[0], masked.shape[0])
    w = min(image.shape[1], masked.shape[1])
    padded[:h, :w] = image[:h, :w]
    _, dx, _ = phase_shift(padded, masked)
    # Projection column c is centred at translation + c * scale.
    return (0.0 - translation) / scale * factor + 0.5 * factor - 0.5 + dx


def volume_rect(client: browser.DevTools) -> dict[str, float] | None:
    return acc.evaluate(client, r"""(() => {
      const nodes=[...document.querySelectorAll('.volume-pane, .pane.volume, [data-pane-content="volume3d"]')];
      const candidates=nodes.length?nodes:[...document.querySelectorAll('img, canvas')]
        .filter(n=>!n.classList.contains('plane-workspace-canvas'));
      let best=null;
      for(const n of candidates){const r=n.getBoundingClientRect();
        if(r.width>50&&r.height>50&&(!best||r.width*r.height>best.width*best.height))
          best={left:r.left,top:r.top,width:r.width,height:r.height,tag:n.tagName,cls:n.className};}
      return best; })()""")


def final_status(client: browser.DevTools) -> str:
    return acc.evaluate(client, r"""(() => [...document.querySelectorAll('body *')]
      .map(n=>n.childElementCount===0?(n.textContent||''):'')
      .find(t=>t.includes('Server volume'))||'')()""") or ""


def capture(client: browser.DevTools, rect: dict[str, float]) -> np.ndarray:
    encoded = client.command("Page.captureScreenshot", {"format": "png", "clip": {
        "x": rect["left"], "y": rect["top"], "width": rect["width"], "height": rect["height"],
        "scale": 1}})["data"]
    return np.asarray(Image.open(io.BytesIO(base64.b64decode(encoded))).convert("L")).astype(float)


def phase_shift(a: np.ndarray, b: np.ndarray) -> tuple[float, float, float]:
    """Sub-pixel (dy, dx) such that b(x) ~= a(x - shift); also the correlation peak."""
    wy = np.hanning(a.shape[0])[:, None]
    wx = np.hanning(a.shape[1])[None, :]
    fa = np.fft.fft2((a - a.mean()) * wy * wx)
    fb = np.fft.fft2((b - b.mean()) * wy * wx)
    r = fb * np.conj(fa)
    r /= np.abs(r) + 1e-9
    c = np.fft.ifft2(r).real
    peak = np.unravel_index(np.argmax(c), c.shape)
    shift = []
    for axis, p in enumerate(peak):
        n = c.shape[axis]
        neighbours = []
        for d in (-1, 0, 1):
            idx = list(peak)
            idx[axis] = (p + d) % n
            neighbours.append(c[tuple(idx)])
        denom = neighbours[0] - 2 * neighbours[1] + neighbours[2]
        sub = 0.5 * (neighbours[0] - neighbours[2]) / denom if abs(denom) > 1e-12 else 0.0
        s = p + sub
        if s > n / 2:
            s -= n
        shift.append(float(s))
    return shift[0], shift[1], float(c.max())


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    parser.add_argument("--primary", required=True)
    parser.add_argument("--instance", required=True)
    parser.add_argument("--shift-um", type=float, default=1000.0)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--save-images")
    parser.add_argument("--height", type=int, default=1000)
    parser.add_argument("--levels", action="store_true",
                        help="render every case as two summed grids (half each), which must look identical")
    parser.add_argument("--three-axis", action="store_true",
                        help="render every case as the equivalent three-axis (x, y, z) field")
    parser.add_argument("--clip-check", action="store_true",
                        help="uniform D moving tissue beyond the layer's left box face must not be clipped")
    parser.add_argument("--clip-overhang-um", type=float, default=2000.0,
                        help="how far beyond the box face the leftmost tissue is moved")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    primary = next(layer for layer in http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/channels")
                   if layer["layerId"] == 0)
    instance = http(origin, "GET", f"/v1/datasets/{q(arguments.instance)}/channels")[0]
    sidecar = json.loads((pathlib.Path(instance["sourcePath"]) / "bspline_displacement_v1.json").read_text())
    shape = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/image")["voxelShapeXyz"]
    focus = [shape[0] / 2, shape[1] / 2, shape[2] / 2]
    s = arguments.shift_um
    cases = {
        "zero": uniform(sidecar, 0.0, 0.0),
        "x1": uniform(sidecar, s, 0.0),
        "x2": uniform(sidecar, 2 * s, 0.0),
        "y1": uniform(sidecar, 0.0, s),
        "sidecar": sidecar,
    }
    nx = sidecar["shape"][1]
    step_column = nx // 2 - 1
    cases["step"] = step_field(sidecar, 2 * s, step_column)
    clip_shift = None
    if arguments.clip_check:
        box_left, box_right = level0_x_box_um(instance)
        tissue_left, _ = tissue_x_extent_um(instance, instance["channels"][2]["windowStart"])
        # Content at scene x is sampled at x + D: D_x > 0 moves the image towards -x, so the
        # leftmost tissue ends up `overhang` beyond the undisplaced box's left face.
        clip_shift = tissue_left - box_left + arguments.clip_overhang_um
        span = (box_left - clip_shift - 4000.0, box_right + 4000.0)
        cases["clipZero"] = covering_uniform(sidecar, 0.0, span)
        cases["clip"] = covering_uniform(sidecar, clip_shift, span)
        report_clip = {"boxLeftUm": box_left, "boxRightUm": box_right, "tissueLeftUm": tissue_left,
                       "shiftUm": clip_shift}
    if arguments.three_axis:
        import zarr
        import bspline_v1
        group = zarr.open_group(instance["sourcePath"], mode="r")
        level = group.attrs["ome"]["multiscales"][0]["datasets"][0]
        scale = level["coordinateTransformations"][0]["scale"][2]
        translation = level["coordinateTransformations"][1]["translation"][2]
        depth = zarr.open_array(f"{instance['sourcePath']}/{level['path']}", mode="r").shape[2]
        low, high = translation - 0.5 * scale, translation + (depth - 0.5) * scale
        spacing = 0.5 * (high - low)
        cases = {name: bspline_v1.add_axis(field, "z", low, high, spacing) for name, field in cases.items()}
        # Side view (camera rotated 90 deg about x) to see the z component: a uniform D_z must
        # move the image along the screen axis that z maps to, by the same scale as x1.
        cases["sideZero"] = copy.deepcopy(cases["zero"])
        cases["sideZ1"] = copy.deepcopy(cases["zero"])
        cases["sideZ1"]["ctrl_um"] = (np.asarray(cases["zero"]["ctrl_um"]) * 0 + np.array([0.0, 0.0, s])[:, None, None, None]).tolist()
        cases["sideX1"] = copy.deepcopy(cases["zero"])
        cases["sideX1"]["ctrl_um"] = (np.asarray(cases["zero"]["ctrl_um"]) * 0 + np.array([s, 0.0, 0.0])[:, None, None, None]).tolist()
    side = [float(np.sin(np.pi / 4)), 0.0, 0.0, float(np.cos(np.pi / 4))]
    if arguments.levels:
        def split(field):
            out = copy.deepcopy(field)
            half = (np.asarray(field["ctrl_um"]) * 0.5).tolist()
            out["ctrl_um"] = half
            out["levels"] = [{"origin_um": field["origin_um"], "spacing_um": field["spacing_um"],
                              "shape": field["shape"], "ctrl_um": half}]
            out["min_reader_version"] = 2
            return out
        cases = {name: split(field) for name, field in cases.items()}
    images: dict[str, np.ndarray] = {}
    report: dict[str, Any] = {"cases": {}, "threeAxis": arguments.three_axis, "levels": arguments.levels}
    executable = browser.chromium_executable(None)
    with browser.chromium_case(executable, "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(arguments.timeout + 30)
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": 1600, "height": arguments.height, "deviceScaleFactor": 1, "mobile": False})
        for name, field in cases.items():
            # The native Palace route requires the visible reference; suppress its intensities
            # with an out-of-range window so the 3D image shows the displaced layer only.
            token = shared_view(origin, primary, instance["datasetId"], primary_visible=True,
                                focus=focus, field=field, primary_window=[60000.0, 65535.0],
                                orientation=side if name in ("sideZero", "sideZ1", "sideX1") else None)
            client.command("Page.navigate", {"url": f"{origin}/?sharedView={q(token)}"})
            acc.wait_until_ready(client, arguments.timeout)
            deadline = time.monotonic() + arguments.timeout
            status = ""
            previous = None
            stable = 0
            while time.monotonic() < deadline:
                status = final_status(client)
                rect = volume_rect(client)
                if rect and "final" in status:
                    image = capture(client, rect)
                    if previous is not None and previous.shape == image.shape and np.abs(previous - image).max() < 1:
                        stable += 1
                        if stable >= 2:
                            break
                    else:
                        stable = 0
                    previous = image
                time.sleep(0.5)
            images[name] = previous
            report["cases"][name] = {"sharedView": token, "status": status, "rect": rect,
                                     "nonuniform": bool(previous is not None and previous.std() > 2)}
            if arguments.save_images and previous is not None:
                path = pathlib.Path(arguments.save_images)
                path.mkdir(parents=True, exist_ok=True)
                Image.fromarray(previous.astype(np.uint8)).save(path / f"3d-{name}.png")
    shifts = {}
    for name in ("x1", "x2", "y1", "sidecar"):
        if images.get(name) is None or images.get("zero") is None:
            continue
        dy, dx, peak = phase_shift(images["zero"], images[name])
        shifts[name] = {"dyPx": dy, "dxPx": dx, "peak": peak,
                        "meanAbsDiff": float(np.abs(images[name] - images["zero"]).mean())}
    for name in ("sideZ1", "sideX1"):
        if images.get(name) is not None and images.get("sideZero") is not None:
            dy, dx, peak = phase_shift(images["sideZero"], images[name])
            shifts[name] = {"dyPx": dy, "dxPx": dx, "peak": peak,
                            "meanAbsDiff": float(np.abs(images[name] - images["sideZero"]).mean())}
    report["shifts"] = shifts
    problems = []
    if arguments.three_axis:
        # Same view, same scale: |z shift| must equal |x shift| for the same |D|, on the other
        # screen axis.
        z1, x1 = shifts.get("sideZ1"), shifts.get("sideX1")
        if not z1 or not x1 or abs(abs(z1["dyPx"]) - abs(x1["dxPx"])) > 0.05 * abs(x1["dxPx"]) + 0.5 \
                or abs(z1["dxPx"]) > 0.5 or abs(x1["dyPx"]) > 0.5:
            problems.append(f"z displacement in the side view: {z1} vs side x {x1}")
    if clip_shift is not None and images.get("clip") is not None and images.get("clipZero") is not None \
            and shifts.get("x1"):
        from scipy import ndimage
        px_per_um = abs(shifts["x1"]["dxPx"]) / s
        expected_dx = float(np.sign(shifts["x1"]["dxPx"])) * clip_shift * px_per_um
        zero, moved = images["clipZero"], images["clip"]
        background = float(np.median(zero[:20, :20]))
        predicted = ndimage.shift(zero, (0.0, expected_dx), order=1, mode="constant", cval=background)
        t_pred, t_moved, t_zero = tissue_mask(predicted), tissue_mask(moved), tissue_mask(zero)
        # The undisplaced box's left face on screen: the zero image's tissue starts
        # (tissue_left - box_left) um right of it.
        cols = np.nonzero(t_zero.sum(axis=0) > 3)[0]
        face_px = cols[0] - (report_clip["tissueLeftUm"] - report_clip["boxLeftUm"]) * px_per_um
        beyond = np.zeros_like(t_pred)
        beyond[:, : max(int(np.floor(face_px)) - 2, 0)] = True
        pred_beyond = int((t_pred & beyond).sum())
        coverage = float((t_moved & t_pred & beyond).sum() / pred_beyond) if pred_beyond else None
        # Mask thresholds on an interpolated prediction lose ~10-15 % everywhere; judge the band
        # beyond the face relative to the whole tissue.
        coverage_all = float((t_moved & t_pred).sum() / max(int(t_pred.sum()), 1))
        dy, dx, peak = phase_shift(zero, moved)
        report_clip.update(expectedDxPx=expected_dx, measuredDxPx=dx, measuredDyPx=dy, facePx=float(face_px),
                           tissuePxBeyondFacePredicted=pred_beyond,
                           tissuePxBeyondFaceRendered=int((t_moved & beyond).sum()),
                           coverageBeyondFace=coverage, coverageAll=coverage_all,
                           relativeCoverageBeyondFace=(coverage / coverage_all) if coverage and coverage_all else coverage,
                           areaRatio=float(t_moved.sum() / max(t_zero.sum(), 1)),
                           meanAbsDiffVsPredicted=float(np.abs(moved - predicted)[t_pred].mean()))
        report["clip"] = report_clip
        if not pred_beyond:
            problems.append("clip check: no tissue predicted beyond the box face")
        elif coverage is None or coverage < 0.8 * coverage_all:
            problems.append(f"clip check: tissue beyond the box face covered {coverage}, "
                            f"vs {coverage_all:.3f} over the whole tissue")
    # Field-frame origin check: locate the step's half-shift column on screen and compare it
    # with the physical transition mapped through the tissue's screen and physical x extents.
    if images.get("step") is not None and images.get("zero") is not None and shifts.get("x1"):
        zero, step = images["zero"], images["step"]
        corners = np.concatenate([zero[:20, :20].ravel(), zero[:20, -20:].ravel(),
                                  zero[-20:, :20].ravel(), zero[-20:, -20:].ravel()])
        background = float(np.median(corners))
        tissue = zero > background + 0.3 * (zero.max() - background)
        # The largest connected component is the tissue; UI chrome (menu button, orientation
        # gizmo, labels) is thin and disconnected.
        from scipy import ndimage
        labels, count = ndimage.label(ndimage.binary_closing(tissue, iterations=2))
        sizes = ndimage.sum(np.ones_like(labels), labels, index=range(1, count + 1))
        tissue = labels == (int(np.argmax(sizes)) + 1)
        cols = np.nonzero(tissue.sum(axis=0) > 3)[0]
        left_px, right_px = float(cols[0]), float(cols[-1])
        band = 48
        profile = []
        for x0 in range(int(left_px), int(right_px) - band, band // 4):
            dy, dx, peak = phase_shift(zero[:, x0:x0 + band], step[:, x0:x0 + band])
            profile.append((x0 + band / 2, dx, peak))
        px_per_um = abs(shifts["x1"]["dxPx"]) / s
        half = -np.sign(shifts["x1"]["dxPx"]) * -1  # direction of the x1 shift
        full = shifts["x1"]["dxPx"] * 2  # expected shift where D = 2s
        crossing = None
        # Only bands with a meaningful correlation peak inside the tissue; the step lies where
        # the fractional shift falls through one half.
        usable = [(x, d / full) for x, d, peak in profile
                  if peak > 0.05 and left_px <= x <= right_px]
        for (xa, ta), (xb, tb) in zip(usable, usable[1:]):
            if (ta - 0.5) * (tb - 0.5) <= 0 and ta != tb:
                crossing = xa + (0.5 - ta) / (tb - ta) * (xb - xa)
                break
        # Screen position of a physical x: register a summed top-down projection of the
        # layer's level-1 data (independent of the renderer) against the zero-field frame at the
        # scale measured from the uniform shift, then map the field's half-step position.
        x0_screen = register_projection(instance, zero, px_per_um)
        transition_um = sidecar["origin_um"][0] + (step_column + 0.5) * sidecar["spacing_um"][0]
        expected = x0_screen + transition_um * px_per_um
        mirrored = expected
        left_um, right_um = tissue_x_extent_um(instance, instance["channels"][2]["windowStart"])
        report["fieldOrigin"] = {
            "profile": profile, "crossingPx": crossing, "expectedPx": expected,
            "expectedMirroredPx": mirrored, "tissuePx": [left_px, right_px],
            "tissueUm": [left_um, right_um], "transitionUm": transition_um,
            "pxPerUm": px_per_um,
        }
        if crossing is None:
            problems.append("step transition not found in the 3D image")
        else:
            error = min(abs(crossing - expected), abs(crossing - mirrored))
            report["fieldOrigin"]["errorPx"] = error
            report["fieldOrigin"]["errorUm"] = error / px_per_um if px_per_um else None
            # One coarse 3D voxel (160 um at the coarse LOD) plus band quantisation.
            # The band estimator itself is biased by ~2 px on exact 2D references; a wrong frame
            # offset (11 mm for this layer) or unit would be > 100 px.
            if px_per_um and error / px_per_um > 1000:
                problems.append(f"step transition is {error / px_per_um:.0f} um from its field position")
    x1, x2, y1 = shifts.get("x1"), shifts.get("x2"), shifts.get("y1")
    if not (x1 and x2 and y1):
        problems.append("missing 3D captures")
    else:
        if abs(x1["dxPx"]) < 2:
            problems.append(f"x displacement did not move the 3D image ({x1})")
        if abs(x2["dxPx"] - 2 * x1["dxPx"]) > max(1.0, 0.1 * abs(x2["dxPx"])):
            problems.append(f"shift is not linear in D: {x1['dxPx']} vs {x2['dxPx']}")
        if abs(x1["dyPx"]) > 1 or abs(y1["dxPx"]) > 1 or abs(y1["dyPx"]) < 2:
            problems.append(f"shift is not axis-separated: x1={x1} y1={y1}")
    report["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(report, indent=1))
    print(json.dumps(shifts, indent=1))
    print("PROBLEMS" if problems else "PASS", problems)
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
