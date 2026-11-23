#!/usr/bin/env python3
"""Real-browser acceptance for B-spline displaced layers in ROZT's retained 2D panes.

The oracle is independent of the renderer: for every presented pane that draws warped tiles it
reads the exact pane camera and backing rectangle from the renderer diagnostics, maps every pane
pixel centre through the reference calibration, the layer's own NGFF frame and the
`bspline_displacement_v1` field (numpy, float64, `bspline_v1.py`), samples the layer's Zarr
level directly with nearest-neighbour lookup and compares the expected intensity with the
workspace canvas pixels (read losslessly with `toDataURL`). The same comparison against the
*undisplaced* layer is reported as a control: it must fail clearly, or the test proves nothing.

Only the warped layer may be visible for the pixel comparison (the script hides others via the
public visibility route before measuring and restores them afterwards).

Example:
  python3 scripts/bspline/bspline_browser_acceptance.py --origin http://127.0.0.1:9877 \
      --primary bspline::... --instance bspline::...  --report /tmp/bspline-acceptance.json
"""

from __future__ import annotations

import argparse
import base64
import io
import json
import math
import pathlib
import statistics
import sys
import time
import urllib.parse
import urllib.request
from typing import Any

import numpy as np
import zarr
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
import bspline_v1  # noqa: E402

HARDWARE_ARGS = (
    "--use-angle=vulkan",
    "--enable-features=Vulkan",
    "--ignore-gpu-blocklist",
    "--enable-gpu-rasterization",
)


def http(origin: str, method: str, path: str, body: Any = None) -> Any:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        origin + path, data=data, method=method, headers={"content-type": "application/json"}
    )
    with urllib.request.urlopen(request, timeout=120) as response:
        text = response.read()
    return json.loads(text) if text else None


def q(value: str) -> str:
    return urllib.parse.quote(value, safe="")


def ngff_levels(root: str) -> list[dict[str, Any]]:
    group = zarr.open_group(root, mode="r")
    ms = group.attrs["ome"]["multiscales"][0]
    out = []
    for dataset in ms["datasets"]:
        scale = dataset["coordinateTransformations"][0]["scale"]
        translation = dataset["coordinateTransformations"][1]["translation"]
        out.append(
            dict(
                path=dataset["path"],
                scale_xyz=np.array(scale[2:][::-1], float),
                translation_xyz=np.array(translation[2:][::-1], float),
            )
        )
    return out


def reference_pane_image(
    camera: list[float],
    rect: list[int],
    plane: str,
    cut: int,
    reference: dict[str, Any],
    layer_root: str,
    layer_level: int,
    channel: int,
    field: bspline_v1.BSplineDisplacement | None,
    placement: dict[str, Any] | None = None,
) -> tuple[np.ndarray, np.ndarray]:
    """Raw expected values (NaN outside the layer) for every pane backing pixel. `placement` is
    the layer's rigid placement (`rotationXyzw`, `translationXyz`): world = R local + t, with
    local = translation + voxel * scale in the layer's corner convention."""
    axes = {"xy": (0, 1, 2), "xz": (0, 2, 1), "yz": (1, 2, 0)}[plane]
    h_axis, v_axis, c_axis = axes
    width, height = rect[2], rect[3]
    o = np.array(camera[0:2], float)
    u = np.array(camera[2:4], float)
    v = np.array(camera[4:6], float)
    m = np.array([[u[0], v[0]], [u[1], v[1]]])
    inv = np.linalg.inv(m)
    py, px = np.mgrid[0:height, 0:width].astype(float) + 0.5
    pix = np.stack([px.ravel() - o[0], py.ravel() - o[1]])
    hv = inv @ pix
    ref_vox = np.zeros((3, hv.shape[1]))
    ref_vox[h_axis] = hv[0]
    ref_vox[v_axis] = hv[1]
    ref_vox[c_axis] = cut + 0.5
    # ROZT continuous voxels are corner based: world = translation + voxel * scale.
    world = reference["translation_xyz"][:, None] + ref_vox * reference["scale_xyz"][:, None]
    levels = ngff_levels(layer_root)
    level0 = levels[0]
    level = levels[layer_level]
    half = level0["scale_xyz"][:, None] * 0.5
    if placement:
        x, y, z, w = placement["rotationXyzw"]
        rotation = np.array([
            [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
            [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
            [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]])
        world = rotation.T @ (world - np.asarray(placement["translationXyz"], float)[:, None])
    phys = world - half  # layer NGFF physical frame (voxel centre convention)
    if field is not None:
        phys = phys + field.at_scene(phys)
    # ROZT level-k matrix uses that level's NGFF scale/translation in the same corner convention.
    vox = (phys + half - level["translation_xyz"][:, None]) / level["scale_xyz"][:, None]
    idx = np.floor(vox).astype(np.int64)
    array = zarr.open_array(f"{layer_root}/{level['path']}", mode="r")
    shape_zyx = array.shape[2:]
    dims = np.array(shape_zyx[::-1])
    inside = np.all((idx >= 0) & (idx < dims[:, None]), axis=0)
    values = np.full(hv.shape[1], np.nan)
    if inside.any():
        lo = idx[:, inside].min(axis=1)
        hi = idx[:, inside].max(axis=1) + 1
        block = np.asarray(array[0, channel, lo[2]:hi[2], lo[1]:hi[1], lo[0]:hi[0]])
        local = idx[:, inside] - lo[:, None]
        values[inside] = block[local[2], local[1], local[0]]
    return values.reshape(height, width), hv.reshape(2, height, width)


def shade(raw: np.ndarray, window: list[float], color: list[int], opacity: float) -> np.ndarray:
    span = max(abs(window[1] - window[0]), 1e-20)
    value = np.clip((raw - window[0]) / span, 0, 1)
    value = np.where(np.isnan(raw), 0, value)
    alpha = value * opacity
    rgb = np.stack([alpha * c / 255.0 for c in color], axis=-1)
    return rgb * 255.0


def canvas_image(client: browser.DevTools) -> np.ndarray:
    url = acc.evaluate(
        client, "document.querySelector('.plane-workspace-canvas')?.toDataURL('image/png')||''"
    )
    if not isinstance(url, str) or not url.startswith("data:image/png;base64,"):
        raise RuntimeError("workspace canvas could not be read")
    image = Image.open(io.BytesIO(base64.b64decode(url.split(",", 1)[1]))).convert("RGB")
    return np.asarray(image).astype(float)


def latest_presented(diagnostics: dict[str, Any]) -> list[dict[str, Any]]:
    for frame in reversed(diagnostics.get("frames", [])):
        scenes = frame.get("presentedScenes", [])
        if scenes:
            return scenes
    return []


def compare(
    canvas: np.ndarray, scene: dict[str, Any], expected_rgb: np.ndarray, inside: np.ndarray
) -> dict[str, Any]:
    left, top, width, height = scene["rect"]
    observed = canvas[top : top + height, left : left + width]
    diff = np.abs(observed - expected_rgb).max(axis=-1)
    scientific = inside & (expected_rgb.max(axis=-1) > 8)
    n = int(scientific.sum())
    mismatch = diff > 3
    return dict(
        scientificPixels=n,
        mismatchFraction=float(mismatch[scientific].mean()) if n else None,
        meanAbsDelta=float(diff[scientific].mean()) if n else None,
        p99AbsDelta=float(np.percentile(diff[scientific], 99)) if n else None,
        observedNonuniform=bool(observed[scientific].std() > 2) if n else False,
    )


def shared_view(origin: str, primary: dict[str, Any], instance_dataset: str, *,
                primary_visible: bool, focus: list[float], field: dict[str, Any] | None,
                pane_preset: str = "pane.volume-review", zoom: float = 1.0,
                primary_window: list[float] | None = None,
                instance_window: list[float] | None = None,
                instance_colors: dict[str, list[int]] | None = None,
                orientation: list[float] | None = None) -> str:
    """Publish an immutable shared view with the two-layer stack and return its token."""
    upper_rev = http(origin, "GET", f"/v1/datasets/{q(instance_dataset)}/channels")[0]["sourceRevision"]
    identity = {"rotationXyzw": [0, 0, 0, 1], "translationXyz": [0, 0, 0]}
    upper = {"instanceId": "upper", "datasetId": instance_dataset, "sourceRevision": upper_rev,
             "visible": True, "translationXyz": primary["transform"]["translation"],
             "placement": identity}
    if field is not None:
        upper["deformation"] = field
    snapshot = {
        "schemaVersion": 2,
        "scene": {
            "camera": {"orientation": orientation or [0, 0, 0, 1], "focusXyz": focus, "zoom": 1.0,
                       "projection": "orthographic"},
            "timepoint": 0,
            "layers": [
                {"stableKey": "image:primary", "kind": "image", "visible": primary_visible, "opacity": 1.0},
                {"stableKey": "image:upper", "kind": "image", "visible": True, "opacity": 1.0},
            ],
            "slicesXyz": focus,
            "channels": [] if primary_window is None and instance_window is None and not instance_colors else [
                {"datasetId": primary["datasetId"], "layerKey": "image:primary",
                 "channelName": channel.get("label"), "sourceIndexFallback": channel["sourceIndex"],
                 "enabled": channel["enabled"], "volumeEnabled": True,
                 "color": [c / 255 for c in channel["colorSrgb"]],
                 "window": primary_window or [channel["windowStart"], channel["windowEnd"]],
                 "opacity": channel["opacity"], "inverted": channel["inverted"],
                 "renderingMode": "volume"}
                for channel in primary["channels"]] + [
                {"datasetId": instance_dataset, "layerKey": "image:upper",
                 "channelName": channel.get("label"), "sourceIndexFallback": channel["sourceIndex"],
                 "enabled": channel["enabled"], "volumeEnabled": True,
                 "color": [c / 255 for c in (instance_colors or {}).get(channel.get("label"), channel["colorSrgb"])],
                 "window": instance_window or [channel["windowStart"], channel["windowEnd"]],
                 "opacity": channel["opacity"], "inverted": channel["inverted"],
                 "renderingMode": "volume"}
                for channel in http(origin, "GET", f"/v1/datasets/{q(instance_dataset)}/channels")[0]["channels"]],
        },
        "workspace": {"panePreset": {"id": pane_preset, "version": 1, "settings": {"viewMode": "grid"}},
                      "zoom2d": [zoom, zoom, zoom]},
        "imageInstances": [
            {"instanceId": "primary", "datasetId": primary["datasetId"],
             "sourceRevision": primary["sourceRevision"], "visible": primary_visible,
             "translationXyz": primary["transform"]["translation"], "placement": identity},
            upper,
        ],
    }
    reply = http(origin, "POST", f"/v1/datasets/{q(primary['datasetId'])}/shared-views",
                 {"snapshot": snapshot})
    return reply["token"]


HIDE_HANDLES_JS = r"""(() => { const changed=[];
  const edit=document.querySelector('.deform-ribbon input[aria-label="Edit knots"]');
  if(edit&&edit.checked){ edit.click(); changed.push('edit'); }
  for (const name of ['Knots','Arrows']) {
    for (const s of document.querySelectorAll('.deform-ribbon select.ribbon-menu')) {
      const o=[...s.options].find(o=>o.textContent.trim()==='\u2713 '+name);
      if(o){ s.value=o.value; s.dispatchEvent(new Event('change',{bubbles:true})); changed.push(name); }
    } }
  return changed; })()"""


def restore_handles(client, changed) -> None:
    for name in changed:
        if name == "edit":
            acc.evaluate(client, r"""document.querySelector('.deform-ribbon input[aria-label="Edit knots"]').click()""")
        else:
            acc.evaluate(client, press_js(name))


def compare_panes(client, scenes, canvas, reference, target, channel, window, field,
                  save_images, tag, require_warp=True, placement=None):
    # Knot handles and arrows are drawn into the canvas by the GPU overlay: compare the image
    # without them, then restore the editing state.
    changed = acc.evaluate(client, HIDE_HANDLES_JS) or []
    if changed:
        acc.wait_for_renderer_quiescence(client, 3, 60)
        time.sleep(0.3)
        acc.wait_for_renderer_quiescence(client, 3, 60)
        canvas = canvas_image(client)
        restore_handles(client, changed)
        time.sleep(0.3)
    storage_levels = (target.get("storage") or {}).get("levels")
    panes = []
    for scene in scenes:
        if (require_warp and scene.get("warpTiles", 0) == 0) or scene.get("camera") is None:
            continue
        semantic = scene["semantic"]
        level = int(semantic["level"])
        if storage_levels:
            level = min(level, int(storage_levels) - 1)
        raw, _ = reference_pane_image(
            scene["camera"], scene["rect"], semantic["plane"], int(semantic["cut"]),
            reference, target["sourcePath"], level, int(channel["sourceIndex"]), field, placement)
        raw_identity, _ = reference_pane_image(
            scene["camera"], scene["rect"], semantic["plane"], int(semantic["cut"]),
            reference, target["sourcePath"], level, int(channel["sourceIndex"]), None)
        expected = shade(raw, window, channel["colorSrgb"], channel["opacity"])
        control = shade(raw_identity, window, channel["colorSrgb"], channel["opacity"])
        inside = ~np.isnan(raw)
        result = dict(
            pane=scene["pane"], semantic=semantic, warpTiles=scene["warpTiles"],
            camera=scene["camera"], rect=scene["rect"], layerLevel=level,
            displaced=compare(canvas, scene, expected, inside),
            undisplacedControl=compare(canvas, scene, control, ~np.isnan(raw_identity)),
        )
        if save_images:
            base = pathlib.Path(save_images)
            base.mkdir(parents=True, exist_ok=True)
            left, top, width, height = scene["rect"]
            name = f"{tag}-{semantic['plane']}-{semantic['cut']}"
            Image.fromarray(canvas[top:top + height, left:left + width].astype(np.uint8)).save(base / f"{name}-browser.png")
            Image.fromarray(np.clip(expected, 0, 255).astype(np.uint8)).save(base / f"{name}-reference.png")
            Image.fromarray(np.clip(control, 0, 255).astype(np.uint8)).save(base / f"{name}-undisplaced.png")
        panes.append(result)
    return panes


def run(arguments: argparse.Namespace) -> dict[str, Any]:
    origin = arguments.origin.rstrip("/")
    primary_layers = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/channels")
    reference_layer = next(layer for layer in primary_layers if layer["layerId"] == 0)
    shape = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/image")["voxelShapeXyz"]
    focus = [shape[0] / 2, shape[1] / 2, arguments.cut_z + 0.5 if arguments.cut_z is not None else shape[2] / 2]
    override = json.loads(pathlib.Path(arguments.field).read_text()) if arguments.field else None
    token = shared_view(origin, reference_layer, arguments.instance,
                        primary_visible=arguments.show_primary or arguments.oracle_primary,
                        focus=focus, field=override, zoom=arguments.zoom,
                        instance_window=[60000.0, 65535.0] if arguments.oracle_primary else None)
    report: dict[str, Any] = {"origin": origin, "primary": arguments.primary, "sharedView": token,
                              "focus": focus}
    executable = browser.chromium_executable(arguments.chromium)
    chromium_args = tuple(arguments.chromium_arg) + (HARDWARE_ARGS if arguments.hardware else ())
    with browser.chromium_case(executable, "none", extra_args=chromium_args) as client:
        client.socket.settimeout(arguments.timeout + 30)
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command(
            "Emulation.setDeviceMetricsOverride",
            {"width": arguments.width, "height": arguments.height,
             "deviceScaleFactor": arguments.dpr, "mobile": False},
        )
        client.command(
            "Page.addScriptToEvaluateOnNewDocument",
            {"source": r"""(() => {
              const clipboard={writeText:async text=>{globalThis.__roztAcceptanceClipboard=text;}};
              try {Object.defineProperty(navigator,'clipboard',{configurable:true,value:clipboard});}
              catch(_error){globalThis.__roztClipboardInstallFailed=true;}
              globalThis.__roztAcceptanceClipboard='';
              // Record the page's view scope so API checks can act on the UI's own live session.
              const fetch0=globalThis.fetch.bind(globalThis);
              globalThis.fetch=(input,init)=>{
                try { for (const h of [init&&init.headers, input&&input.headers]) {
                        const v=h&&(h.get?h.get('x-rozt-view'):h['x-rozt-view']);
                        if(v) globalThis.__roztViewScope=v; }
                      const m=String(input&&input.url||input).match(/[?&]viewScope=([^&]+)/);
                      if(m) globalThis.__roztViewScope=decodeURIComponent(m[1]);
                      if(/\/placement(\?|$)/.test(String(input&&input.url||input)))
                        globalThis.__roztPlacementRequests=(globalThis.__roztPlacementRequests||0)+1;
                    } catch(_error) {}
                return fetch0(input,init); };
            })();"""},
        )
        started = time.monotonic()
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={q(token)}"})
        ready = acc.wait_until_ready(client, arguments.timeout)
        # The knot tools live in the Deform ribbon tab; open it before measuring so every
        # measurement uses the same pane layout.
        report["deformTab"] = open_deform_tab(client)
        report["ready"] = ready
        diagnostics = wait_for_warp(client, arguments.timeout)
        report["firstWarpedImageSeconds"] = time.monotonic() - started
        report["gpu"] = acc.gpu_identity(diagnostics)
        report["transport"] = diagnostics.get("transport")
        scenes = latest_presented(diagnostics)
        canvas = canvas_image(client)
        live = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")
        report["deformationsEndpoint"] = {"live": len(live["live"]), "saved": len(live["saved"])}
        target_field = override
        if target_field is None:
            sidecar = pathlib.Path(http(origin, "GET", f"/v1/datasets/{q(arguments.instance)}/channels")[0]["sourcePath"]) / "bspline_displacement_v1.json"
            target_field = json.loads(sidecar.read_text())
        field = bspline_v1.BSplineDisplacement.from_json(target_field)
        target = http(origin, "GET", f"/v1/datasets/{q(arguments.instance)}/channels")[0]
        ref_levels = ngff_levels(reference_layer["sourcePath"])
        reference = dict(
            scale_xyz=np.array(reference_layer["transform"]["scale"], float),
            translation_xyz=np.array(reference_layer["transform"]["translation"], float),
        )
        assert np.allclose(reference["scale_xyz"], ref_levels[0]["scale_xyz"])
        channel = next(c for c in target["channels"] if c["enabled"])
        window = [channel["windowStart"], channel["windowEnd"]]
        if arguments.oracle_primary:
            # Regression oracle for the unchanged native tile path: the undisplaced reference
            # layer alone (the displaced layer is hidden through its window).
            target = reference_layer
            channel = next(c for c in target["channels"] if c["enabled"])
            window = [channel["windowStart"], channel["windowEnd"]]
            field = None
        panes = compare_panes(client, scenes, canvas, reference, target, channel, window,
                              field, arguments.save_images, "initial",
                              require_warp=not arguments.oracle_primary)
        report["panes"] = panes
        report["cardInitial"] = card_fold_state(client)
        report["initialMaxJacobianEntry"] = None if field is None else field.max_jacobian_entry()
        report["diagnosticsSummary"] = {
            "warpVolumeUploads": diagnostics.get("warpVolumeUploads"),
            "warpFieldUploads": diagnostics.get("warpFieldUploads"),
            "warpDrawCalls": diagnostics.get("warpDrawCalls"),
            "gpuBytesHighWater": diagnostics.get("gpuBytesHighWater"),
        }
        if arguments.interaction:
            report["interaction"] = interaction_benchmark(client, arguments)
        if arguments.drag:
            report["drag"] = drag_test(client, arguments, origin, reference, target, channel,
                                       window, field)
            report["drag"]["cardAfter"] = card_fold_state(client)
            if arguments.edit_actions and not report["drag"].get("error"):
                report["editActions"] = edit_actions_test(client, arguments, origin, reference,
                                                          target, channel, window, field)
        if arguments.ribbon_check:
            report["ribbon"] = ribbon_check(client, arguments, origin)
        if arguments.levels_test:
            report["levels"] = levels_test(client, arguments, origin, reference, target, channel, window, field)
        if arguments.volume_test:
            report["volume"] = volume_test(client, arguments, origin, reference, target, channel, window, field)
        if arguments.grid_test:
            report["grid"] = grid_test(client, arguments, origin, reference, target, channel, window, field)
        if arguments.refit_test:
            report["refit"] = refit_test(client, arguments, origin, reference, target, channel, window, field)
        if arguments.rigid_test:
            report["rigid"] = rigid_test(client, arguments, origin, reference, target, channel, window)
        if arguments.select_test:
            report["selection"] = selection_test(client, arguments, origin, reference, target, channel, window)
        if arguments.clamp_test:
            report["clamp"] = clamp_test(client, arguments, origin, reference, target, channel, window)
        if arguments.screenshot:
            # Expand the displaced layer's card so its controls are visible, then capture.
            acc.evaluate(client, r"""(() => {
              const controls=document.querySelector('.deformation-controls'); if(!controls) return false;
              let node=controls; while(node && !node.querySelector(':scope > .card-header')) node=node.parentElement;
              const button=node?.querySelector(':scope > .card-header .card-disclosure');
              if(button && button.getAttribute('aria-expanded')!=='true') button.click();
              return true; })()""")
            time.sleep(0.5)
            if arguments.tint:
                acc.evaluate(client, f"""(() => {{
                  const t=[...document.querySelectorAll('.deformation-controls input[type=number]')][0];
                  if(!t) return false; t.value='{arguments.tint}';
                  t.dispatchEvent(new Event('change',{{bubbles:true}})); return true; }})()""")
                time.sleep(1.5)
            encoded = client.command("Page.captureScreenshot", {"format": "png"}).get("data")
            pathlib.Path(arguments.screenshot).write_bytes(base64.b64decode(encoded))
    problems = []
    if not report["panes"]:
        problems.append("no presented pane drew warped tiles")
    for pane in report["panes"]:
        d = pane["displaced"]
        c = pane["undisplacedControl"]
        if not d["scientificPixels"] or d["scientificPixels"] < 1000:
            problems.append(f"{pane['pane']}: too few scientific pixels {d['scientificPixels']}")
            continue
        if d["mismatchFraction"] > 0.01:
            problems.append(f"{pane['pane']}: displaced mismatch {d['mismatchFraction']:.4f} > 1%")
        if not d["observedNonuniform"]:
            problems.append(f"{pane['pane']}: browser pixels are uniform")
        if not arguments.oracle_primary and c["mismatchFraction"] is not None and c["mismatchFraction"] < 5 * max(d["mismatchFraction"], 0.002):
            problems.append(f"{pane['pane']}: undisplaced control is not discriminative ({c['mismatchFraction']:.4f})")
    drag = report.get("drag")
    if arguments.drag:
        if not drag or drag.get("error"):
            problems.append(f"drag test failed: {drag and drag.get('error')}")
        else:
            if len(drag["changedKnots"]) != 1:
                problems.append(f"drag changed {len(drag['changedKnots'])} knots")
            for pane in drag["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"after drag {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
    if not report.get("deformTab"):
        problems.append("the Deform ribbon tab did not open")
    ribbon = report.get("ribbon")
    if arguments.ribbon_check:
        r = ribbon or {}
        if len(r.get("layerOptions") or []) < 2:
            problems.append(f"layer picker lists {r.get('layerOptions')}")
        if not (r.get("closedAfterView") and r.get("cardButton") and r.get("reopenedFromCard")):
            problems.append(f"Open Deform tab from the card failed: {r}")
        if not (r.get("knotWidth1") and r.get("knotWidth2") and r["knotWidth2"] > 1.6 * r["knotWidth1"]):
            problems.append(f"knot size did not scale the handles: {r.get('knotWidth1')} -> {r.get('knotWidth2')}")
        if r.get("knotsWhenOff") != 0 or not r.get("knotsWhenOn"):
            problems.append(f"Knots toggle: {r.get('knotsWhenOff')} off, {r.get('knotsWhenOn')} on")
        added = r.get("addedField")
        if not added or added["maxAbs"] != 0 or added["reason"] != "add field":
            problems.append(f"Add field on the plain layer: {added}")
        if not r.get("knotsAfterAdd") or r.get("knotTitlesAfterAdd") != ["|D| = 0.0 µm"]:
            problems.append(f"knots after Add field: {r.get('knotsAfterAdd')} {r.get('knotTitlesAfterAdd')}")
    rigid = report.get("rigid")
    if arguments.rigid_test:
        r = rigid or {}
        if "whole layer" not in (r.get("routing") or "") or not r.get("gizmoRigid"):
            problems.append(f"All selected: routing {r.get('routing')}, rigid gizmo {r.get('gizmoRigid')}")
        expected_steps = {"translate": "move layer", "rotate": "rotate layer", "undo1": "undo", "undo2": "undo", "redo": "redo"}
        for name, reason in expected_steps.items():
            step = r.get(name) or {"error": "missing"}
            if step.get("error"):
                problems.append(f"rigid {name}: {step['error']}")
                continue
            if step["reason"] != reason:
                problems.append(f"rigid {name}: reason {step['reason']}")
            if step["fieldMaxDiffUm"] > 1e-9:
                problems.append(f"rigid {name}: the field changed by {step['fieldMaxDiffUm']} um")
            for pane in step["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"rigid {name} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
            if not step["panes"]:
                problems.append(f"rigid {name}: no warped pane compared")
        t = (r.get("translate") or {}).get("translation")
        e = r.get("expectedTranslationUm")
        if not t or not e or abs(t[0] - e[0]) > 0.03 * abs(e[0]) + 50 or abs(t[1] - e[1]) > 0.03 * abs(e[1]) + 50 or abs(t[2]) > 1e-6:
            problems.append(f"translation {t} vs expected {e}")
        rot = r.get("rotate") or {}
        if rot.get("angleDeg") is None or abs(rot["angleDeg"] - 25) > 1.5 or abs(abs(rot["axis"][2]) - 1) > 1e-6:
            problems.append(f"rotation {rot.get('angleDeg')} about {rot.get('axis')}")
        u1, u2, rd = (r.get(k) or {} for k in ("undo1", "undo2", "redo"))
        close = lambda a, b: a is not None and b is not None and max(abs(x - y) for x, y in zip(a, b)) < 1e-6
        if not close(u1.get("translation"), (r.get("translate") or {}).get("translation")) or (u1.get("angleDeg") or 0) > 1e-6:
            problems.append(f"first Undo did not restore the translated placement: {u1.get('translation')} {u1.get('angleDeg')}")
        if u2.get("translation") is None or max(abs(v) for v in u2["translation"]) > 1e-6 or (u2.get("angleDeg") or 0) > 1e-6:
            problems.append(f"second Undo did not restore the identity placement: {u2.get('translation')}")
        # Undo, Undo, Redo: the redo stack's top is the state the second Undo left (translated).
        if not close(rd.get("translation"), (r.get("translate") or {}).get("translation")) or (rd.get("angleDeg") or 0) > 1e-6:
            problems.append(f"Redo did not restore the translated placement: {rd.get('translation')}")
        if r.get("routingNone") != "no knots selected" or not r.get("noRigidControls"):
            problems.append(f"routing readout {r.get('routingNone')!r}, no rigid controls {r.get('noRigidControls')}")
    lv = report.get("levels")
    if arguments.levels_test:
        lv = lv or {"error": "missing"}
        if lv.get("error"):
            problems.append(f"levels: {lv['error']}")
        else:
            r = lv["refine"]
            if r["levels"] != 1 or r["minReaderVersion"] != 2 or r["maxDifferenceUm"] > 1e-6:
                problems.append(f"Refine region: {r['levels']} levels, version {r['minReaderVersion']}, change {r['maxDifferenceUm']}")
            for name in ("fineDrag", "coarseDrag"):
                d = lv.get(name) or {"error": "missing"}
                if d.get("error"):
                    problems.append(f"levels {name}: {d['error']}")
                    continue
                if not isinstance(d["changedBaseKnots"], list) or len(d["changedBaseKnots"]) != 1 or not d["levelsUnchanged"]:
                    problems.append(f"levels {name}: changed {d['changedBaseKnots']}, levels unchanged {d['levelsUnchanged']}")
                if d["foldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                    problems.append(f"levels {name}: total fold bound {d['foldBound']:.4f}")
            # The handles shown are the edited grid's: all of the small fine grid, then the coarse.
            fine_shape = lv["refine"]["baseShape"]
            if lv.get("fineDrag", {}).get("handlesInXy") != fine_shape[0] * fine_shape[1] \
                    or lv.get("afterEditHandles") == lv.get("fineDrag", {}).get("handlesInXy"):
                problems.append(f"handles: fine {lv.get('fineDrag', {}).get('handlesInXy')} (grid {fine_shape}), after Edit {lv.get('afterEditHandles')}")
            m = lv.get("merge") or {}
            if m.get("levels") != 0 or m.get("minReaderVersion") is not None or m.get("reportedErrorUm") is None \
                    or abs(m["reportedErrorUm"] - m["maxDifferenceUm"]) > 0.02 * m["maxDifferenceUm"] + 0.02:
                problems.append(f"Merge: {({k: v for k, v in m.items() if k != 'panes'})}")
            if (lv.get("undo") or {}).get("levels") != 1 or (lv.get("undo") or {}).get("maxDifferenceUm", 1) > 1e-6:
                problems.append(f"Undo after merge: {lv.get('undo')}")
            if not lv.get("removePending") or lv.get("savedAfterCancel"):
                problems.append(f"Remove preview {lv.get('removePending')}, saved after Cancel {lv.get('savedAfterCancel')}")
            for name in ("refine", "fineDrag", "coarseDrag", "merge"):
                for pane in (lv.get(name) or {}).get("panes", []):
                    d = pane["displaced"]
                    if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                        problems.append(f"levels {name} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
    volume = report.get("volume")
    if arguments.volume_test:
        v = volume or {"error": "missing"}
        if v.get("error"):
            problems.append(f"volume: {v['error']}")
        else:
            if v["axes"] != ["x", "y", "z"]:
                problems.append(f"Add z knots gave axes {v['axes']}")
            if v["addMaxDifferenceUm"] > 1e-6:
                problems.append(f"Add z knots changed the field by {v['addMaxDifferenceUm']} um inside the image")
            if any(n == 0 for n in v["knotsPerPane"]):
                problems.append(f"knot handles per pane {v['knotsPerPane']}")
            if len(v["dragChangedKnots"]) != 1 or not v["dragDeltaUm"] or abs(v["dragDeltaUm"][2]) < 1.0:
                problems.append(f"XZ drag changed {v['dragChangedKnots']} by {v['dragDeltaUm']}")
            if v["dragFoldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"XZ drag fold bound {v['dragFoldBound']:.4f}")
            for name in ("addPanes", "dragPanes"):
                for pane in v[name]:
                    d = pane["displaced"]
                    if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                        problems.append(f"volume {name} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
                if len(v[name]) < 3:
                    problems.append(f"volume {name}: only {len(v[name])} warped panes compared")
            if v.get("undoMaxDiffUm", 1) > 1e-6:
                problems.append(f"Undo after the XZ drag differs by {v.get('undoMaxDiffUm')} um")
    grid = report.get("grid")
    if arguments.grid_test:
        for st in (grid or {}).get("steps", []):
            name = st["name"]
            if st.get("error"):
                problems.append(f"grid {name}: {st['error']}")
                continue
            if name == "coarsen-cancel":
                if st.get("savedAfterCancel") or st.get("pending") is None:
                    problems.append(f"grid {name}: pending {st.get('pending')}, saved after Cancel {st.get('savedAfterCancel')}")
                continue
            if st["expectExact"] and st["maxDifferenceUm"] > 1e-3:
                problems.append(f"grid {name}: not exact ({st['maxDifferenceUm']:.4g} um)")
            if "reportedErrorUm" in st and abs(st["reportedErrorUm"] - st["maxDifferenceUm"]) > 0.02 * st["maxDifferenceUm"] + 0.02:
                problems.append(f"grid {name}: reported {st['reportedErrorUm']} um, measured {st['maxDifferenceUm']:.3f} um")
            if st["foldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"grid {name}: fold bound {st['foldBound']:.4f}")
            for pane in st["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"grid {name} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
            if not st["panes"]:
                problems.append(f"grid {name}: no warped pane compared")
        if (grid or {}).get("undoFromCoarse", 0) <= 0 or (grid or {}).get("undoMaxDifferenceUm", 1) > 1e-3:
            problems.append(f"Undo after coarsen: {(grid or {}).get('undoShape')} diff to original {(grid or {}).get('undoMaxDifferenceUm')}")
    refit = report.get("refit")
    if arguments.refit_test:
        f = refit or {"error": "missing"}
        if f.get("error"):
            problems.append(f"refit: {f['error']}")
        else:
            if f["reason"] != "refit rigid":
                problems.append(f"refit reason {f['reason']}")
            if f["fieldMaxAbsAfter"] > 0.5 * f["fieldMaxAbsBefore"]:
                problems.append(f"refit left {f['fieldMaxAbsAfter']:.1f} of {f['fieldMaxAbsBefore']:.1f} um in the field")
            if f.get("reportedChangeUm") is None or f["mappingChangeMaxUm"] > f["reportedChangeUm"] + 1.0:
                problems.append(f"mapping changed {f['mappingChangeMaxUm']:.2f} um, reported {f.get('reportedChangeUm')}")
            for pane in f["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"refit {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
            if f.get("undoFieldMaxDiffUm", 1) > 1e-6 or any(abs(v) > 1e-6 for v in (f.get("undoPlacement") or {}).get("translationXyz", [1])):
                problems.append(f"Undo after refit: field diff {f.get('undoFieldMaxDiffUm')}, placement {f.get('undoPlacement')}")
    sel = report.get("selection")
    if arguments.select_test:
        sel = sel or {}
        if sel.get("rectSelected") != sel.get("block"):
            problems.append(f"rectangle selected {sel.get('rectSelected')} instead of {sel.get('block')}")
        if sel.get("afterShiftClick") != 5 or sel.get("afterCtrlClick") != 4:
            problems.append(f"Shift/Ctrl click: {sel.get('afterShiftClick')} / {sel.get('afterCtrlClick')}")
        for name in ("translate", "rotate", "far", "typed"):
            step = sel.get(name) or {"error": "missing"}
            if step.get("error"):
                problems.append(f"select {name}: {step['error']}")
                continue
            if not step["onlySelectedChanged"]:
                problems.append(f"select {name}: unselected knots changed {step['changedKnots']}")
            if step["rigidErrorUm"] > 1.0:
                problems.append(f"select {name}: not rigid ({step['rigidErrorUm']:.3f} um)")
            if step["foldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"select {name}: fold bound {step['foldBound']:.4f}")
            for pane in step["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"select {name} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
        if (sel.get("far") or {}).get("ribbonClamped") is None:
            problems.append("a gizmo motion beyond the fold limit was not shown as clamped")
        if (sel.get("translate") or {}).get("ribbonClamped") is not None:
            problems.append("a small gizmo motion was shown as clamped")
        rotate = sel.get("rotate") or {}
        if rotate and not rotate.get("error") and not (2.0 < abs(rotate.get("angleDeg", 0)) < 8.0):
            problems.append(f"gizmo rotation angle {rotate.get('angleDeg')}")
        typed = sel.get("typed") or {}
        if typed and not typed.get("error") and not (4.9 < typed.get("angleDeg", 0) < 5.1):
            problems.append(f"Rotate +5° turned the selection by {typed.get('angleDeg')}°")
        after_a = sel.get("afterA") or [0, -1]
        if after_a[0] != after_a[1] or sel.get("afterAltA") != 0:
            problems.append(f"A selected {after_a}, Alt+A left {sel.get('afterAltA')}")
        f0, f2 = sel.get("falloff0") or {}, sel.get("falloff2") or {}
        if f0.get("error") or f2.get("error") or not f0 or not f2:
            problems.append(f"falloff drags: {f0.get('error')} / {f2.get('error')}")
        else:
            if f0["changedKnots"] != 1 or f2["changedKnots"] <= 1:
                problems.append(f"falloff changed {f0['changedKnots']} / {f2['changedKnots']} knots")
            if f2["knotMovedUm"] < 1.5 * f0["knotMovedUm"]:
                problems.append(f"falloff moved the knot {f2['knotMovedUm']:.1f} um vs {f0['knotMovedUm']:.1f} um alone")
            if max(f0["foldBound"], f2["foldBound"]) > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"falloff fold bounds {f0['foldBound']:.4f} / {f2['foldBound']:.4f}")
        if sel.get("afterEscape") != 0:
            problems.append(f"Escape left {sel.get('afterEscape')} knots selected")
        if sel.get("undoMaxDiffUm", 1) > 1e-6:
            problems.append(f"Undo after Rotate +5° differs by {sel.get('undoMaxDiffUm')} um")
    clamp = report.get("clamp")
    if arguments.clamp_test:
        limit = bspline_v1.MAX_JACOBIAN_ENTRY
        if not clamp or clamp.get("error"):
            problems.append(f"clamp test failed: {clamp and clamp.get('error')}")
        else:
            if len(clamp["changedKnots"]) != 1:
                problems.append(f"clamped drag changed {len(clamp['changedKnots'])} knots")
            if clamp["savedMaxJacobianEntry"] > limit * (1 + 1e-9):
                problems.append(f"clamped drag saved a fold bound {clamp['savedMaxJacobianEntry']:.4f} > {limit}")
            if not (clamp["cardAfter"] or {}).get("clamped"):
                problems.append("card does not show the clamped knot")
            mid, end = clamp["track"][0], clamp["track"][-1]
            if mid["handle"] and end["handle"] and math.dist(mid["handle"], end["handle"]) > 1.5:
                problems.append(f"knot kept following the pointer past the limit ({math.dist(mid['handle'], end['handle']):.1f} px)")
            for pane in clamp["panes"]:
                d = pane["displaced"]
                if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                    problems.append(f"after clamped drag {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
            if not clamp["panes"]:
                problems.append("after clamped drag: no warped pane to compare")
            api = clamp.get("api") or {}
            if (api.get("multiKnot") or {}).get("status") != 400:
                problems.append(f"server accepted a multi-knot folding grid: {api.get('multiKnot')}")
            single = api.get("singleKnot") or {}
            if single.get("status") != 200 or single.get("maxJacobianEntry", 1e9) > limit * (1 + 1e-9):
                problems.append(f"server did not clamp a single-knot API edit: {single}")
    if arguments.expect_exceeds:
        if not (report.get("cardInitial") or {}).get("exceeds"):
            problems.append("card does not mark the loaded field as exceeding the fold limit")
        if (report.get("initialMaxJacobianEntry") or 0) <= bspline_v1.MAX_JACOBIAN_ENTRY:
            problems.append("--expect-exceeds: the loaded field does not exceed the limit")
    if arguments.expect_unclamped and report.get("drag"):
        drag = report["drag"]
        if (drag.get("cardAfter") or {}).get("clamped"):
            problems.append("a drag within the fold limit was marked clamped")
        if drag.get("savedMaxJacobianEntry") is not None and drag["savedMaxJacobianEntry"] >= bspline_v1.MAX_JACOBIAN_ENTRY:
            problems.append("--expect-unclamped: the drag reached the fold limit")
    for step in report.get("editActions") or []:
        if step.get("error"):
            problems.append(f"{step['action']}: {step['error']}")
            continue
        if step["savedMaxAbsDiffUm"] > 1e-6:
            problems.append(f"{step['action']}: saved grid differs from expected by {step['savedMaxAbsDiffUm']:.3g} um")
        for pane in step["panes"]:
            d = pane["displaced"]
            if d["scientificPixels"] and d["mismatchFraction"] > 0.01:
                problems.append(f"after {step['action']} {pane['pane']}: mismatch {d['mismatchFraction']:.4f}")
        if not step["panes"]:
            problems.append(f"after {step['action']}: no warped pane to compare")
    report["problems"] = problems
    return report


PRESS_JS = r"""((text, scope) => {
  const b=[...document.querySelectorAll(scope+' button')].find(x=>x.textContent.trim()===text);
  if(b){ if(b.disabled) return false; b.click(); return true; }
  const clean=t=>t.replace(/^[\u2713\u2003\s]+/,'').trim();
  for(const s of document.querySelectorAll('.deform-ribbon select.ribbon-menu')){
    const o=[...s.options].find(o=>o.value&&(clean(o.textContent)===text||clean(o.textContent).startsWith(text+' ')));
    if(o){ if(o.disabled||s.disabled) return false; s.value=o.value; s.dispatchEvent(new Event('change',{bubbles:true})); return true; }
  }
  return null; })"""


def press_js(text: str, scope: str = ".deform-ribbon") -> str:
    """JS expression: click the ribbon button `text`, else pick the ribbon menu entry `text`."""
    return f"{PRESS_JS}({json.dumps(text)}, {json.dumps(scope)})"


def set_falloff(client, radius: float) -> bool:
    return acc.evaluate(client, f"""(() => {{ const i=document.querySelector('input[aria-label="Proportional editing radius"]');
      if(!i) return false; i.value='{radius}'; i.dispatchEvent(new Event('change',{{bubbles:true}})); return true; }})()""")


def set_edit_knots(client, value: bool = True) -> bool:
    return acc.evaluate(client, f"""(() => {{ const i=document.querySelector('.deform-ribbon input[aria-label="Edit knots"]');
      if(!i) return null; if(i.checked!=={json.dumps(value)}) i.click(); return i.checked; }})()""")


def open_deform_tab(client) -> bool:
    """Click the Deform ribbon tab (the knot tools moved there from the layer card)."""
    opened = acc.evaluate(client, r"""(() => {
      const tab=[...document.querySelectorAll('.ribbon-tab')].find(b=>b.textContent.trim()==='Deform');
      if(!tab) return false; tab.click(); return true; })()""")
    deadline = time.monotonic() + 10
    while opened and time.monotonic() < deadline:
        if acc.evaluate(client, "!!document.querySelector('.ribbon-body .deform-ribbon')"):
            enable_test_hooks(client)
            set_falloff(client, 0)
            return True
        time.sleep(0.1)
    return False


def ribbon_check(client, arguments, origin) -> dict[str, Any]:
    """Deform tab skeleton: layer picker, the card's "Open Deform tab", knot display options and
    Add field on a plain layer (a zero field: saved, knots shown, nothing displaced)."""
    js = lambda expression: acc.evaluate(client, expression)
    out: dict[str, Any] = {}
    out["layerOptions"] = js(r"""[...document.querySelectorAll('select[aria-label="Layer to deform"] option')]
      .map(o=>({value:o.value,text:o.textContent.trim(),selected:o.selected}))""")
    # Leave the tab, then reopen it from the layer card.
    js(r"""[...document.querySelectorAll('.ribbon-tab')].find(b=>b.textContent.trim()==='View').click()""")
    time.sleep(0.5)
    out["closedAfterView"] = not js("!!document.querySelector('.ribbon-body .deform-ribbon')")
    out["cardButton"] = js(r"""(() => { const b=[...document.querySelectorAll('.deformation-summary button')]
      .find(x=>x.textContent.trim()==='Open Deform tab'); if(!b) return false; b.click(); return true; })()""")
    time.sleep(0.5)
    out["reopenedFromCard"] = js("!!document.querySelector('.ribbon-body .deform-ribbon')")
    # GPU handles have no DOM size; the Display menu's checked "Knot size" entry is the state.
    radius = lambda: js(r"""(() => { const o=[...document.querySelectorAll('.deform-ribbon select.ribbon-menu option')]
      .find(o=>/^\u2713 Knot size /.test(o.textContent.trim())); return o ? Number(o.textContent.trim().split(' ').pop()) : null; })()""")
    set_number = lambda label, value: js(f"""(() => {{ const i=document.querySelector('input[aria-label="{label}"]');
      if(!i) return false; i.value='{value}'; i.dispatchEvent(new Event('change',{{bubbles:true}})); return true; }})()""")
    out["knotWidth1"] = radius()
    js(press_js("Knot size 2"))
    time.sleep(0.4)
    out["knotWidth2"] = radius()
    js(press_js("Knot size 1"))
    # Display menu entries toggle; the result is the new state (the entry's check mark).
    def toggle(text):
        js(press_js(text))
        time.sleep(0.2)
        return js(f"""[...document.querySelectorAll('.deform-ribbon select.ribbon-menu option')]
          .some(o=>o.textContent.trim()==={json.dumps("\u2713 " + text)})""")
    # Handles show while Edit knots is on; Display ▾ Knots shows them otherwise (default off).
    out["knotsWhenOff"] = len(knot_handles(client))
    out["knotsOn"] = toggle("Knots")
    time.sleep(0.6)
    out["knotsWhenOn"] = len(knot_handles(client))
    # Add field on the plain primary layer (made visible first: knots are shown for the targeted
    # layer only while it is visible).
    out["primaryShown"] = js(r"""(() => { const boxes=[...document.querySelectorAll('.card-title input[type=checkbox]')]
      .filter(b=>!b.checked); if(boxes.length!==1) return boxes.length; boxes[0].click(); return true; })()""")
    time.sleep(1.0)
    out["selectPrimary"] = js(r"""(() => { const s=document.querySelector('select[aria-label="Layer to deform"]');
      const o=[...s.options].find(o=>o.value==='primary'); if(!o) return false; s.value='primary';
      s.dispatchEvent(new Event('change',{bubbles:true})); return true; })()""")
    time.sleep(0.3)
    out["addFieldEnabled"] = js(r"""(() => { const b=[...document.querySelectorAll('.deform-ribbon button')]
      .find(x=>x.textContent.trim()==='Add field'); if(!b||b.disabled) return false; b.click(); return true; })()""")
    deadline = time.monotonic() + 20
    saved = None
    while time.monotonic() < deadline:
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        saved = next((r for r in records if r["layer"]["instanceId"] == "primary"), None)
        if saved:
            break
        time.sleep(0.25)
    if saved:
        field = saved["layer"]["deformation"]["field"]
        out["addedField"] = {"reason": saved.get("reason"), "shape": field["shape"],
                             "spacing": field["spacing_um"], "origin": field["origin_um"],
                             "maxAbs": float(np.abs(np.asarray(field["ctrl_um"])).max())}
    time.sleep(1.0)
    out["fieldStatus"] = js(r"""document.querySelector('.deform-ribbon .deformation-fold')?.textContent.trim()||null""")
    out["knotsAfterAdd"] = len(knot_handles(client))
    out["knotTitlesAfterAdd"] = sorted({k["title"].split(") ", 1)[1] for k in knot_handles(client)})
    return out


def displayed_positions(field, knots) -> np.ndarray:
    """Where each knot's tissue is displayed: the solution x of x + D(x) = knot."""
    out = []
    for i, j in knots:
        p = field.origin + np.array([j * field.spacing[0], i * field.spacing[1]])
        x = p.copy()
        for _ in range(80):
            x = p - field(x[0], x[1])
        out.append(x)
    return np.asarray(out)


def selection_test(client, arguments, origin, reference, target, channel, window) -> dict[str, Any]:
    """Rectangle/click selection, gizmo translate and rotate, a gizmo motion beyond the fold limit
    and the Rotate menu. After each motion the selected knots must have moved rigidly (one vector,
    or one angle about one pivot), only their coefficients may change, and the panes must match
    the saved grid."""
    js = lambda expression, **kw: acc.evaluate(client, expression, **kw)
    mouse = lambda kind, x, y, buttons=0, modifiers=0: client.command("Input.dispatchMouseEvent", {
        "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1,
        "modifiers": modifiers})

    def drag_path(points, modifiers=0):
        mouse("mousePressed", *points[0], 1, modifiers)
        for x, y in points[1:]:
            mouse("mouseMoved", x, y, 1, modifiers)
            time.sleep(1 / 60)
        mouse("mouseReleased", *points[-1], 0, modifiers)

    def click(x, y, modifiers=0):
        mouse("mousePressed", x, y, 1, modifiers)
        mouse("mouseReleased", x, y, 0, modifiers)
        time.sleep(0.3)

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["layer"]["deformation"]["revision"] != previous["layer"]["deformation"]["revision"]):
                return record
            time.sleep(0.25)
        return None

    def selected_knots():
        return sorted({tuple(int(v) for v in k["title"].split("(")[1].split(")")[0].split(", "))
                       for k in knot_handles(client) if k["selected"]})

    def gizmo():
        return js(r"""(() => { const c=document.querySelector('.deformation-gizmo-centre'),
          r=document.querySelector('.deformation-gizmo-ring'); if(!c||!r) return null;
          const a=c.getBoundingClientRect(), b=r.getBoundingClientRect();
          return {x:a.left+a.width/2, y:a.top+a.height/2, ring:b.width/2}; })()""")

    def check_motion(name, before_field, record, knots, kind):
        field = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        changed = sorted(map(tuple, np.argwhere(np.abs(field.ctrl - before_field.ctrl).max(axis=0) > 1e-6).tolist()))
        before = displayed_positions(before_field, knots)
        after = displayed_positions(field, knots)
        result = {"reason": record.get("reason"), "changedKnots": [list(k) for k in changed],
                  "onlySelectedChanged": set(changed) <= set(knots), "foldBound": field.max_jacobian_entry()}
        if kind == "translate":
            vectors = after - before
            result["vectorMean"] = vectors.mean(axis=0).tolist()
            result["rigidErrorUm"] = float(np.abs(vectors - vectors.mean(axis=0)).max())
        else:
            pivot = before.mean(axis=0)
            angles = np.unwrap(np.arctan2(*(after - pivot).T[::-1]) - np.arctan2(*(before - pivot).T[::-1]))
            # A rotation about any pivot: the rigid fit of after vs before.
            centred_b, centred_a = before - before.mean(axis=0), after - after.mean(axis=0)
            u, _, vt = np.linalg.svd(centred_b.T @ centred_a)
            rotation = (u @ vt).T
            fitted = centred_b @ rotation.T + after.mean(axis=0)
            result["angleDeg"] = float(np.degrees(np.arctan2(rotation[1, 0], rotation[0, 0])))
            result["rigidErrorUm"] = float(np.abs(fitted - after).max())
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        canvas = canvas_image(client)
        result["panes"] = compare_panes(client, latest_presented(diagnostics), canvas, reference, target,
                                        channel, window, field, arguments.save_images, f"select-{name}")
        return result, field

    out: dict[str, Any] = {}
    set_edit_knots(client, True)
    time.sleep(0.5)
    anchors = acc.dom_geometry(client)["anchors"]
    xy = anchors[0]
    cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
    handles = {}
    for k in knot_handles(client):
        if xy["left"] < k["x"] < xy["left"] + xy["width"] and xy["top"] < k["y"] < xy["top"] + xy["height"]:
            i, j = (int(v) for v in k["title"].split("(")[1].split(")")[0].split(", "))
            handles[(i, j)] = (k["x"], k["y"])
    base = min((k for k in handles if all((k[0] + a, k[1] + b) in handles for a in (0, 1) for b in (0, 1))),
               key=lambda k: (handles[k][0] - cx) ** 2 + (handles[k][1] - cy) ** 2)
    block = sorted((base[0] + a, base[1] + b) for a in (0, 1) for b in (0, 1))
    xs = [handles[k][0] for k in block]
    ys = [handles[k][1] for k in block]
    rect = (min(xs) - 8, min(ys) - 8, max(xs) + 8, max(ys) + 8)
    drag_path([(rect[0], rect[1]), (rect[0] + 10, rect[1] + 6),
               ((rect[0] + rect[2]) / 2, (rect[1] + rect[3]) / 2), (rect[2], rect[3])])
    time.sleep(0.4)
    out["block"] = [list(k) for k in block]
    out["rectSelected"] = [list(k) for k in selected_knots()]
    out["countText"] = js("document.querySelector('.deformation-selection-count')?.textContent")
    extra = next(k for k in sorted(handles, key=lambda k: (handles[k][0] - cx) ** 2 + (handles[k][1] - cy) ** 2) if k not in block)
    click(*handles[extra], modifiers=8)  # Shift adds
    out["afterShiftClick"] = len(selected_knots())
    click(*handles[extra], modifiers=2)  # Ctrl toggles it off
    out["afterCtrlClick"] = len(selected_knots())
    if arguments.save_images:
        pathlib.Path(arguments.save_images).mkdir(parents=True, exist_ok=True)
        shot = client.command("Page.captureScreenshot", {"format": "png"}).get("data")
        (pathlib.Path(arguments.save_images) / "selection-gizmo.png").write_bytes(base64.b64decode(shot))

    live = lambda: bspline_v1.BSplineDisplacement.from_json(js(f"""(async () => {{
      const r=await fetch('/v1/datasets/{q(arguments.primary)}/deformations',{{headers:{{'x-rozt-view':globalThis.__roztViewScope||''}}}});
      return (await r.json()).live.find(l=>l.datasetId==={json.dumps(arguments.instance)}).deformation.field; }})()""", await_promise=True))
    # Gizmo translate (small), rotate (small), translate far beyond the fold limit.
    for name, kind in (("translate", "translate"), ("rotate", "rotate"), ("far", "translate")):
        g = gizmo()
        if not g:
            out[name] = {"error": "no gizmo"}
            continue
        before_field, before_record = live(), saved()
        if name == "translate":
            points = [(g["x"] + 8 * t / 10, g["y"] - 5 * t / 10) for t in range(11)]
        elif name == "far":
            points = [(g["x"] + 260 * t / 30, g["y"]) for t in range(31)]
        else:
            angles = np.radians(np.linspace(0, -6, 13))  # screen y is down: -6 deg on screen
            points = [(g["x"] + g["ring"] * np.cos(a), g["y"] + g["ring"] * np.sin(a)) for a in angles]
        drag_path(points)
        limited = js(r"""document.querySelector('.deform-ribbon .deformation-clamped')?.textContent.trim()||null""")
        record = wait_saved(before_record)
        if not record:
            out[name] = {"error": "not persisted"}
            continue
        result, _ = check_motion(name, before_field, record, block, kind)
        result["ribbonClamped"] = limited
        out[name] = result
        # Each motion starts from the same grid: undo it before the next one.
        undo_from = saved()
        js(press_js('Undo'))
        wait_saved(undo_from)
        time.sleep(0.3)
    # Rotate menu: +5 degrees about the pivot (field axis 0 towards 1), one saved edit.
    before_field, before_record = live(), saved()
    out["rotateMenu"] = js(press_js("+5°"))
    record = wait_saved(before_record)
    if record:
        out["typed"], _ = check_motion("typed", before_field, record, block, "rotate")
    key = lambda k, code, vk, modifiers=0: [client.command("Input.dispatchKeyEvent", {
        "type": kind, "key": k, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers})
        for kind in ("keyDown", "keyUp")]
    total = len({k["title"].split(")")[0] for k in knot_handles(client)})
    # A selects every knot (shown in this pane), Alt+A none, A again, Esc none.
    key("a", "KeyA", 65)
    time.sleep(0.4)
    out["afterA"] = [len(selected_knots()), total]
    out["countAfterA"] = js("document.querySelector('.deformation-selection-count')?.textContent")
    key("a", "KeyA", 65, 1)
    time.sleep(0.4)
    out["afterAltA"] = len(selected_knots())
    key("a", "KeyA", 65)
    time.sleep(0.3)
    key("Escape", "Escape", 27)
    time.sleep(0.4)
    out["afterEscape"] = len(selected_knots())
    before_record = saved()
    js(press_js('Undo'))
    record = wait_saved(before_record)
    if record:
        undone = np.asarray(record["layer"]["deformation"]["field"]["ctrl_um"])
        out["undoMaxDiffUm"] = float(np.abs(undone - before_field.ctrl).max())
    # Proportional editing: drag one knot far with falloff 0, then 2 knot spacings. The knot
    # alone stops early at the fold limit; with falloff its neighbours follow and it goes
    # further; the grid never folds.
    centre = min(handles, key=lambda k: (handles[k][0] - cx) ** 2 + (handles[k][1] - cy) ** 2)
    for radius in (0, 2):
        set_falloff(client, radius)
        time.sleep(0.2)
        hx, hy = next((t["x"], t["y"]) for t in knot_handles(client)
                      if tuple(int(v) for v in t["title"].split("(")[1].split(")")[0].split(", ")) == centre)
        before_field, before_record = live(), saved()
        drag_path([(hx + 240 * t / 30, hy) for t in range(31)])
        record = wait_saved(before_record)
        if not record:
            out[f"falloff{radius}"] = {"error": "not persisted"}
            continue
        field = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        changed = np.argwhere(np.abs(field.ctrl - before_field.ctrl).max(axis=0) > 1e-6)
        moved = displayed_positions(field, [centre]) - displayed_positions(before_field, [centre])
        out[f"falloff{radius}"] = {"changedKnots": int(len(changed)), "knotMovedUm": float(np.hypot(*moved[0])),
                                   "foldBound": field.max_jacobian_entry(),
                                   "clamped": js(r"""document.querySelector('.deform-ribbon .deformation-clamped')?.textContent.trim()||null""")}
        undo_from = saved()
        js(press_js('Undo'))
        wait_saved(undo_from)
        time.sleep(0.3)
    set_falloff(client, 0)
    return out


def quaternion_angle_axis(q) -> tuple[float, list[float]]:
    x, y, z, w = q
    angle = 2 * np.degrees(np.arccos(np.clip(w, -1, 1)))
    norm = np.sqrt(x * x + y * y + z * z)
    axis = [x / norm, y / norm, z / norm] if norm > 1e-12 else [0.0, 0.0, 1.0]
    if angle > 180:
        angle, axis = 360 - angle, [-a for a in axis]
    return float(angle), [float(a) for a in axis]


def rigid_test(client, arguments, origin, reference, target, channel, window) -> dict[str, Any]:
    """Whole-layer routing: with every knot selected the gizmo moves the layer's rigid placement
    (field unchanged), saved atomically with the field; Undo/Redo restore both. Pixels are
    checked against the oracle with the recorded placement."""
    js = lambda expression, **kw: acc.evaluate(client, expression, **kw)
    mouse = lambda kind, x, y, buttons=0: client.command("Input.dispatchMouseEvent", {
        "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1})

    def drag_path(points):
        mouse("mousePressed", *points[0], 1)
        for x, y in points[1:]:
            mouse("mouseMoved", x, y, 1)
            time.sleep(1 / 30)
        mouse("mouseReleased", *points[-1], 0)

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["savedAtMs"] != previous["savedAtMs"]
                           or record["layer"]["deformation"]["revision"] != previous["layer"]["deformation"]["revision"]):
                return record
            time.sleep(0.25)
        return None

    def button(text):
        js(press_js(text))

    def gizmo():
        return js(r"""(() => { const c=document.querySelector('.deformation-gizmo-centre'),
          r=document.querySelector('.deformation-gizmo-ring'), g=document.querySelector('.deformation-gizmo');
          if(!c||!r) return null; const a=c.getBoundingClientRect(), b=r.getBoundingClientRect();
          return {x:a.left+a.width/2, y:a.top+a.height/2, ring:b.width/2, rigid:g.classList.contains('rigid')}; })()""")

    sidecar = np.asarray(json.loads((pathlib.Path(target["sourcePath"]) / "bspline_displacement_v1.json").read_text())["ctrl_um"])

    def check(name, record):
        layer = record["layer"]
        field = bspline_v1.BSplineDisplacement.from_json(layer["deformation"]["field"])
        placement = layer.get("placement")
        angle, axis = quaternion_angle_axis(placement["rotationXyzw"]) if placement else (None, None)
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        time.sleep(1.0)
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        canvas = canvas_image(client)
        panes = compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                              window, field, arguments.save_images, f"rigid-{name}", placement=placement)
        return {"reason": record.get("reason"), "fieldMaxDiffUm": float(np.abs(field.ctrl - sidecar).max()),
                "translation": placement and placement["translationXyz"], "angleDeg": angle, "axis": axis,
                "panes": panes}

    out: dict[str, Any] = {}
    set_edit_knots(client, True)
    button("All")
    time.sleep(0.5)
    out["routing"] = js("document.querySelector('.deformation-selection-count')?.textContent")
    g = gizmo()
    out["gizmoRigid"] = g and g["rigid"]
    # Pixels per micrometre in the XY pane, from the renderer camera, for the expected translation.
    scenes = latest_presented(acc.wait_for_renderer_quiescence(client, 3, arguments.timeout))
    xy = next(s for s in scenes if s["semantic"]["plane"] == "xy")
    um_per_px = [reference["scale_xyz"][0] / abs(xy["camera"][2]), reference["scale_xyz"][1] / abs(xy["camera"][5])]
    previous = saved()
    requests_before = js("globalThis.__roztPlacementRequests||0")
    # Visible tissue in the XY pane during the drag, relative to before it (retained pixels).
    left, top, width, height = xy["rect"]
    tissue = lambda: int((canvas_image(client)[top:top + height, left:left + width].max(axis=-1) > 24).sum())
    before_pixels = tissue()
    visible = []
    points = [(g["x"] + 20 * t / 12, g["y"] + 12 * t / 12) for t in range(13)]
    mouse("mousePressed", *points[0], 1)
    for x, y in points[1:]:
        mouse("mouseMoved", x, y, 1)
        time.sleep(1 / 30)
        visible.append(tissue() / max(before_pixels, 1))
    mouse("mouseReleased", *points[-1], 0)
    out["translateVisibleFractionDuringDrag"] = [round(v, 3) for v in visible]
    released = time.monotonic()
    record = wait_saved(previous)
    out["translateSavedAfterReleaseS"] = time.monotonic() - released
    acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
    out["translateQuietAfterReleaseS"] = time.monotonic() - released
    out["placementRequestsDuringDrag"] = js("globalThis.__roztPlacementRequests||0") - requests_before
    out["translate"] = check("translate", record) if record else {"error": "not persisted"}
    out["expectedTranslationUm"] = [20 * um_per_px[0], 12 * um_per_px[1]]
    g = gizmo()
    previous = saved()
    angles = np.radians(np.linspace(0, -25, 26))
    drag_path([(g["x"] + g["ring"] * np.cos(a), g["y"] + g["ring"] * np.sin(a)) for a in angles])
    record = wait_saved(previous)
    out["rotate"] = check("rotate", record) if record else {"error": "not persisted"}
    for step, text in (("undo1", "Undo"), ("undo2", "Undo"), ("redo", "Redo")):
        previous = saved()
        button(text)
        record = wait_saved(previous)
        out[step] = check(step, record) if record else {"error": "not persisted"}
    # The rigid part stays hidden: no placement controls; routing is shown as small text.
    button("None")
    time.sleep(0.3)
    out["routingNone"] = js("document.querySelector('.deformation-selection-count')?.textContent")
    out["noRigidControls"] = js(r"""![...document.querySelectorAll('.deform-ribbon label')]
      .some(l=>/Whole layer|Hide rigid/.test(l.textContent))""")
    return out


def refit_test(client, arguments, origin, reference, target, channel, window, field) -> dict[str, Any]:
    """Refit rigid: the rigid part of the loaded field moves into the placement (one saved
    record), the displayed mapping over the image changes by at most the reported amount
    (checked independently here), pixels match the oracle with the new placement, and Undo
    restores field and placement."""
    js = lambda expression: acc.evaluate(client, expression)

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["savedAtMs"] != previous["savedAtMs"]):
                return record
            time.sleep(0.25)
        return None

    def mapping(fld, placement, points_world):
        # Layer-physical source position shown at each world point (pull-back through P and D).
        half = np.asarray(reference["scale_xyz"])[:, None] * 0.5
        w = points_world
        if placement:
            x, y, z, qw = placement["rotationXyzw"]
            rotation = np.array([
                [1 - 2 * (y * y + z * z), 2 * (x * y - z * qw), 2 * (x * z + y * qw)],
                [2 * (x * y + z * qw), 1 - 2 * (x * x + z * z), 2 * (y * z - x * qw)],
                [2 * (x * z - y * qw), 2 * (y * z + x * qw), 1 - 2 * (x * x + y * y)]])
            w = rotation.T @ (w - np.asarray(placement["translationXyz"], float)[:, None])
        phys = w - half
        d = fld(phys[0], phys[1])
        return phys[:2] + d

    out: dict[str, Any] = {}
    previous = saved()
    js(press_js('Refit rigid'))
    record = wait_saved(previous)
    if not record:
        return {"error": "not persisted"}
    time.sleep(0.5)
    out["readout"] = js("document.querySelector('.deform-ribbon .deformation-refit')?.textContent")
    layer = record["layer"]
    new_field = bspline_v1.BSplineDisplacement.from_json(layer["deformation"]["field"])
    placement = layer.get("placement")
    out["reason"] = record.get("reason")
    out["placement"] = placement
    out["angleDeg"], out["axis"] = quaternion_angle_axis(placement["rotationXyzw"])
    out["fieldMaxAbsBefore"] = float(np.abs(field.ctrl).max())
    out["fieldMaxAbsAfter"] = float(np.abs(new_field.ctrl).max())
    # Displayed mapping over the image (level-0 extent in x/y), old vs new.
    levels = ngff_levels(target["sourcePath"])
    shape = zarr.open_array(f"{target['sourcePath']}/{levels[0]['path']}", mode="r").shape
    lo = levels[0]["translation_xyz"] - 0.5 * levels[0]["scale_xyz"]
    hi = lo + np.array([shape[4], shape[3], shape[2]]) * levels[0]["scale_xyz"]
    gx, gy = np.meshgrid(np.linspace(lo[0], hi[0], 81), np.linspace(lo[1], hi[1], 81))
    world = np.stack([gx.ravel(), gy.ravel(), np.zeros(gx.size)]) + np.asarray(reference["scale_xyz"])[:, None] * 0.5
    old = mapping(field, None, world)
    new = mapping(new_field, placement, world)
    out["mappingChangeMaxUm"] = float(np.hypot(*(new - old)).max())
    reported = out["readout"] and float(out["readout"].split("max change ")[1].split(" ")[0])
    out["reportedChangeUm"] = reported
    diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
    time.sleep(1.0)
    diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
    canvas = canvas_image(client)
    out["panes"] = compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                                 window, new_field, arguments.save_images, "refit", placement=placement)
    previous = saved()
    js(press_js('Undo'))
    record = wait_saved(previous)
    if record:
        undone = np.asarray(record["layer"]["deformation"]["field"]["ctrl_um"])
        out["undoFieldMaxDiffUm"] = float(np.abs(undone - field.ctrl).max())
        out["undoPlacement"] = record["layer"].get("placement")
    return out


def field_max_difference(a, b) -> float:
    """Largest |D_a - D_b| on a dense grid over both supports (independent of ROZT)."""
    lows = np.minimum(a.origin - 2 * a.spacing, b.origin - 2 * b.spacing)
    highs = np.maximum(a.origin + (np.array(a.shape[::-1]) + 1) * a.spacing,
                       b.origin + (np.array(b.shape[::-1]) + 1) * b.spacing)
    step = np.minimum(a.spacing, b.spacing) / 4
    xs = np.arange(lows[0], highs[0] + step[0], step[0])
    ys = np.arange(lows[1], highs[1] + step[1], step[1])
    gx, gy = np.meshgrid(xs, ys)
    return float(np.abs(a(gx, gy) - b(gx, gy)).max())


def grid_test(client, arguments, origin, reference, target, channel, window, field) -> dict[str, Any]:
    """Grid operations: Refine x2 and Extend are exact; Coarsen x2 and Crop are previewed with
    their max |delta D| (checked independently) and applied or cancelled; pixels match the saved
    grid; Undo restores the previous grid."""
    js = lambda expression: acc.evaluate(client, expression)

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["savedAtMs"] != previous["savedAtMs"]):
                return record
            time.sleep(0.25)
        return None

    def press(text):
        return bool(js(press_js(text)))

    def pending():
        return js("document.querySelector('.deform-ribbon .deformation-pending')?.textContent||null")

    def pixels(name, fld):
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        canvas = canvas_image(client)
        return compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                             window, fld, arguments.save_images, f"grid-{name}")

    out: dict[str, Any] = {"steps": []}
    current = field

    def step(name, button, expect_exact, apply=True):
        nonlocal current
        previous = saved()
        result: dict[str, Any] = {"name": name, "pressed": press(button)}
        if not result["pressed"]:
            result["error"] = f"{button} unavailable"
            out["steps"].append(result)
            return result
        time.sleep(0.5)
        text = pending()
        result["pending"] = text
        if text is not None:
            result["reportedErrorUm"] = float(text.split("= ")[1].split(" ")[0])
            if not apply:
                press("Cancel")
                time.sleep(1.0)
                result["savedAfterCancel"] = saved() != previous
                out["steps"].append(result)
                return result
            press("Apply")
        record = wait_saved(previous)
        if not record:
            result["error"] = "not persisted"
            out["steps"].append(result)
            return result
        new = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        result.update(reason=record.get("reason"), shape=list(new.shape), spacing=new.spacing.tolist(),
                      maxDifferenceUm=field_max_difference(current, new), expectExact=expect_exact,
                      foldBound=new.max_jacobian_entry())
        result["panes"] = pixels(name, new)
        current = new
        out["steps"].append(result)
        return result

    step("refine", "Refine ×2", True)
    step("coarsen-refined", "Coarsen ×2", True)
    step("extend", "Extend by one knot", True)
    step("crop", "Crop", True)
    step("coarsen-cancel", "Coarsen ×2", False, apply=False)
    step("coarsen", "Coarsen ×2", False)
    before_undo = current
    previous = saved()
    press("Undo")
    record = wait_saved(previous)
    if record:
        undone = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        out["undoShape"] = list(undone.shape)
        out["undoMaxDifferenceUm"] = field_max_difference(undone, field)
        out["undoFromCoarse"] = field_max_difference(undone, before_undo)
    return out


def volume_test(client, arguments, origin, reference, target, channel, window, field) -> dict[str, Any]:
    """Three-axis fields: "Add z knots" is exact over the image; knots show in XY, XZ and YZ; a
    knot dragged in the XZ pane moves one knot (with a z component) and every pane matches the
    numpy reference of the saved three-axis grid; Undo restores the grid."""
    js = lambda expression: acc.evaluate(client, expression)
    mouse = lambda kind, x, y, buttons=0: client.command("Input.dispatchMouseEvent", {
        "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1})

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["savedAtMs"] != previous["savedAtMs"]):
                return record
            time.sleep(0.25)
        return None

    def pixels(name, fld):
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        time.sleep(0.5)
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        canvas = canvas_image(client)
        return compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                             window, fld, arguments.save_images, f"volume-{name}")

    out: dict[str, Any] = {}
    previous = saved()
    out["addButton"] = js(press_js("Add z knots"))
    record = wait_saved(previous)
    if not record:
        return {"error": "Add z knots was not persisted", **out}
    deep = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
    out["axes"], out["shape"], out["reason"] = list(deep.axes), list(deep.shape), record.get("reason")
    # Exact over the image: compare with the two-axis field on a grid inside the image box.
    levels = ngff_levels(target["sourcePath"])
    shape = zarr.open_array(f"{target['sourcePath']}/{levels[0]['path']}", mode="r").shape
    lo = levels[0]["translation_xyz"] - 0.5 * levels[0]["scale_xyz"]
    hi = lo + np.array([shape[4], shape[3], shape[2]]) * levels[0]["scale_xyz"]
    gx, gy, gz = np.meshgrid(*(np.linspace(lo[d], hi[d], 21) for d in range(3)), indexing="ij")
    flat = field(gx, gy)
    full = deep(gx, gy, gz)
    out["addMaxDifferenceUm"] = float(max(np.abs(full[:2] - flat).max(), np.abs(full[2]).max()))
    out["addPanes"] = pixels("added", deep)
    # Knot handles in every pane.
    js(r"""(() => { const l=[...document.querySelectorAll('.deform-ribbon label')].find(x=>x.textContent.trim()==='Edit knots');
      const i=l.querySelector('input'); if(!i.checked) i.click(); })()""")
    time.sleep(0.8)
    anchors = acc.dom_geometry(client)["anchors"]
    knots = knot_handles(client)
    inside = lambda k, a: a["left"] < k["x"] < a["left"] + a["width"] and a["top"] < k["y"] < a["top"] + a["height"]
    out["knotsPerPane"] = [sum(1 for k in knots if inside(k, a)) for a in anchors[:3]]
    out["titleSample"] = next((k["title"] for k in knots), None)
    # Drag the XZ-pane knot nearest that pane's centre (anchors are XY, XZ, YZ).
    xz = anchors[1]
    cx, cy = xz["left"] + xz["width"] / 2, xz["top"] + xz["height"] / 2
    candidates = [k for k in knots if inside(k, xz)]
    if not candidates:
        return {"error": "no knot handles in the XZ pane", **out}
    knot = min(candidates, key=lambda k: (k["x"] - cx) ** 2 + (k["y"] - cy) ** 2)
    out["draggedTitle"] = knot["title"]
    previous = saved()
    mouse("mousePressed", knot["x"], knot["y"], 1)
    for t in range(1, 11):
        mouse("mouseMoved", knot["x"] + 5 * t / 10, knot["y"] - 3 * t / 10, 1)
        time.sleep(1 / 30)
    mouse("mouseReleased", knot["x"] + 5, knot["y"] - 3, 0)
    record = wait_saved(previous)
    if not record:
        return {"error": "the XZ knot drag was not persisted", **out}
    moved = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
    changed = np.argwhere(np.abs(moved.ctrl - deep.ctrl).max(axis=0) > 1e-6).tolist()
    out["dragChangedKnots"] = changed
    out["dragDeltaUm"] = [float(v) for v in (moved.ctrl - deep.ctrl)[:, changed[0][0], changed[0][1], changed[0][2]]] if len(changed) == 1 else None
    out["dragFoldBound"] = moved.max_jacobian_entry()
    out["dragPanes"] = pixels("dragged", moved)
    previous = saved()
    js(press_js('Undo'))
    record = wait_saved(previous)
    if record:
        out["undoMaxDiffUm"] = float(np.abs(np.asarray(record["layer"]["deformation"]["field"]["ctrl_um"]) - deep.ctrl).max())
    return out


def levels_test(client, arguments, origin, reference, target, channel, window, field) -> dict[str, Any]:
    """Region refinement: Refine region keeps the mapping and saves two grids
    (min_reader_version 2); knots of the fine grid and, after Edit, of the coarse grid can be
    dragged; pixels match the summed-grid oracle; Merge is previewed with its error; Undo
    restores; Remove is previewed and cancelled."""
    js = lambda expression: acc.evaluate(client, expression)
    mouse = lambda kind, x, y, buttons=0: client.command("Input.dispatchMouseEvent", {
        "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1})

    def drag_path(points):
        mouse("mousePressed", *points[0], 1)
        for x, y in points[1:]:
            mouse("mouseMoved", x, y, 1)
            time.sleep(1 / 30)
        mouse("mouseReleased", *points[-1], 0)

    def saved():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    def wait_saved(previous, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            record = saved()
            if record and (previous is None or record["savedAtMs"] != previous["savedAtMs"]):
                return record
            time.sleep(0.25)
        return None

    def press(text, scope=".deform-ribbon"):
        return bool(js(press_js(text, scope)))

    def toggle(text, value):
        js(f"""(() => {{ const l=[...document.querySelectorAll('.deform-ribbon label')].find(x=>x.textContent.trim()==={json.dumps(text)});
          const i=l.querySelector('input'); if(i.checked!=={json.dumps(value)}) i.click(); }})()""")
        time.sleep(0.4)

    def pixels(name, fld):
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        time.sleep(0.5)
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        canvas = canvas_image(client)
        return compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                             window, fld, arguments.save_images, f"levels-{name}")

    def xy_handles():
        xy = acc.dom_geometry(client)["anchors"][0]
        out = {}
        for k in knot_handles(client):
            if xy["left"] < k["x"] < xy["left"] + xy["width"] and xy["top"] < k["y"] < xy["top"] + xy["height"]:
                i, j = (int(v) for v in k["title"].split("(")[1].split(")")[0].split(", ")[:2])
                out[(i, j)] = (k["x"], k["y"])
        return xy, out

    def drag_knot_near_centre(name, previous_field):
        xy, handles = xy_handles()
        cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
        key = min(handles, key=lambda k: (handles[k][0] - cx) ** 2 + (handles[k][1] - cy) ** 2)
        x, y = handles[key]
        previous = saved()
        drag_path([(x + 3 * t / 8, y - 2 * t / 8) for t in range(9)])
        record = wait_saved(previous)
        if not record:
            return {"error": "not persisted"}, previous_field
        new = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        doc = record["layer"]["deformation"]["field"]
        changed_base = np.argwhere(np.abs(new.ctrl - previous_field.ctrl).max(axis=0) > 1e-6).tolist() \
            if new.ctrl.shape == previous_field.ctrl.shape else "geometry"
        levels_same = len(new.levels) == len(previous_field.levels) and all(
            a.ctrl.shape == b.ctrl.shape and np.allclose(a.ctrl, b.ctrl) for a, b in zip(new.levels, previous_field.levels))
        result = {"knot": list(key), "handlesInXy": len(handles), "baseShape": list(new.ctrl.shape),
                  "changedBaseKnots": changed_base, "levelsUnchanged": levels_same,
                  "foldBound": new.max_jacobian_entry(), "levels": len(doc.get("levels", [])),
                  "panes": pixels(name, new)}
        return result, new

    out: dict[str, Any] = {}
    # Select a 2x2 block of knots near the XY pane centre.
    set_edit_knots(client, True)
    xy, handles = xy_handles()
    cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
    base = min((k for k in handles if all((k[0] + a, k[1] + b) in handles for a in (0, 1) for b in (0, 1))),
               key=lambda k: (handles[k][0] - cx) ** 2 + (handles[k][1] - cy) ** 2)
    block = [(base[0] + a, base[1] + b) for a in (0, 1) for b in (0, 1)]
    xs, ys = [handles[k][0] for k in block], [handles[k][1] for k in block]
    drag_path([(min(xs) - 8, min(ys) - 8), (min(xs) + 2, min(ys) + 2), (max(xs) + 8, max(ys) + 8)])
    time.sleep(0.4)
    out["selected"] = js("document.querySelector('.deformation-selection-count')?.textContent")
    previous = saved()
    out["refinePressed"] = press("Refine region")
    record = wait_saved(previous)
    if not record:
        return {"error": "Refine region was not persisted", **out}
    doc = record["layer"]["deformation"]["field"]
    refined = bspline_v1.BSplineDisplacement.from_json(doc)
    out["refine"] = {"reason": record.get("reason"), "levels": len(doc.get("levels", [])),
                     "minReaderVersion": doc.get("min_reader_version"),
                     "baseSpacing": doc["spacing_um"], "baseShape": doc["shape"],
                     "maxDifferenceUm": field_max_difference_total(field, refined),
                     "panes": pixels("refined", refined)}
    out["levelText"] = js("document.querySelector('.deformation-levels')?.textContent")
    # Drag a fine knot (dragging an unselected knot selects it alone and moves it).
    out["fineDrag"], current = drag_knot_near_centre("fine", refined)
    # Edit the coarse grid and drag one of its knots.
    press("Edit level 1:")
    time.sleep(1.0)
    out["afterEditHandles"] = len(xy_handles()[1])
    # "Edit" swaps the grids locally; the drag's baseline is the fine-drag field, swapped.
    out["coarseDrag"], current = drag_knot_near_centre("coarse", swap_base(current))
    # Merge the fine level into the coarse grid: preview, Apply.
    previous = saved()
    press("Merge level 1")
    time.sleep(0.8)
    pending = js("document.querySelector('.deform-ribbon .deformation-pending')?.textContent||null")
    out["mergePending"] = pending
    before_merge = current
    press("Apply")
    record = wait_saved(previous)
    if record:
        merged = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        out["merge"] = {"levels": len(record["layer"]["deformation"]["field"].get("levels", [])),
                        "minReaderVersion": record["layer"]["deformation"]["field"].get("min_reader_version"),
                        "reportedErrorUm": pending and float(pending.split("= ")[1].split(" ")[0]),
                        "maxDifferenceUm": field_max_difference_total(before_merge, merged),
                        "panes": pixels("merged", merged)}
    previous = saved()
    press("Undo")
    record = wait_saved(previous)
    if record:
        undone = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
        out["undo"] = {"levels": len(undone.levels), "maxDifferenceUm": field_max_difference_total(before_merge, undone)}
    time.sleep(0.5)
    press("Remove level 1")
    time.sleep(0.8)
    out["removePending"] = js("document.querySelector('.deform-ribbon .deformation-pending')?.textContent||null")
    previous = saved()
    press("Cancel")
    time.sleep(1.0)
    out["savedAfterCancel"] = saved()["savedAtMs"] != previous["savedAtMs"]
    return out


def swap_base(field):
    """The field with its base grid and first level swapped (same sum)."""
    level = field.levels[0]
    out = bspline_v1.BSplineDisplacement(level.origin, level.spacing, level.ctrl, field.axes)
    out.levels = [bspline_v1.BSplineDisplacement(field.origin, field.spacing, field.ctrl, field.axes)] + list(field.levels[1:])
    return out


def field_max_difference_total(a, b) -> float:
    """Largest |D_a - D_b| of two (possibly multi-grid) fields on a dense grid over their supports."""
    grids = [a, b] + list(a.levels) + list(b.levels)
    lows = np.min([g.origin - 2 * g.spacing for g in grids], axis=0)
    highs = np.max([g.origin + (np.array(g.shape[::-1]) + 1) * g.spacing for g in grids], axis=0)
    step = np.min([g.spacing for g in grids], axis=0) / 4
    gx, gy = np.meshgrid(np.arange(lows[0], highs[0] + step[0], step[0]), np.arange(lows[1], highs[1] + step[1], step[1]))
    return float(np.abs(a(gx, gy) - b(gx, gy)).max())


def card_fold_state(client) -> dict[str, Any]:
    """The displaced layer card's fold status line: bound text, exceeds and clamped markers."""
    return acc.evaluate(client, r"""(() => {
      const line=document.querySelector('.deformation-controls .deformation-fold');
      return {text: line ? line.textContent.trim() : null,
              exceeds: !!document.querySelector('.deformation-controls .deformation-exceeds'),
              clamped: document.querySelector('.deformation-controls .deformation-clamped')?.textContent.trim() || null};
    })()""")


KNOTS_JS = r"""(() => { const out=[]; const hooks=globalThis.__roztKnotHandles||{};
  for (const pane of document.querySelectorAll('.pane.ortho')) {
    const label=(pane.querySelector('.pane-label')?.textContent||'').trim().slice(0,2).toUpperCase();
    const entry=hooks[label]; if(!entry) continue; const r=pane.getBoundingClientRect(); const m=entry.map;
    for (const h of entry.handles) {
      const [i,j,k,x,y,sel,dims,mag]=h; const sx=r.left+m[0]+m[2]*x+m[4]*y, sy=r.top+m[1]+m[3]*x+m[5]*y;
      if (sx<r.left||sx>r.right||sy<r.top||sy>r.bottom) continue;
      const idx=dims>2?`${i}, ${j}, ${k}`:`${i}, ${j}`;
      out.push({x:sx,y:sy,w:1,pane:label,selected:!!sel,title:`knot (${idx}) |D| = ${mag.toFixed(1)} \u00b5m`}); } }
  return out; })()"""


def enable_test_hooks(client) -> None:
    acc.evaluate(client, "globalThis.__roztTestHooks=true")


def knot_handles(client) -> list[dict[str, Any]]:
    """Knot handles visible in the 2D panes (client coordinates), from the overlay's test hook:
    handles are drawn on the GPU and have no DOM nodes."""
    return acc.evaluate(client, KNOTS_JS)


def clamp_test(client, arguments, origin, reference, target, channel, window):
    """Drag the XY knot nearest the pane centre far beyond the fold limit. The knot must stop at
    the limit, the card must say it is clamped, the saved grid must satisfy the bound with one
    changed knot, and the panes must match the saved grid. Then check that the server applies the
    same rule to API edits (one knot clamped, a multi-knot folding grid rejected)."""
    limit = bspline_v1.MAX_JACOBIAN_ENTRY
    def saved_record():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None
    before = saved_record()
    before_rev = before and before["layer"]["deformation"]["revision"]
    live_before = acc.evaluate(client, f"""(async () => {{
      const r=await fetch('/v1/datasets/{q(arguments.primary)}/deformations',{{headers:{{'x-rozt-view':globalThis.__roztViewScope||''}}}}); const d=await r.json();
      return d.live.find(l=>l.datasetId==={json.dumps(arguments.instance)}); }})()""", await_promise=True)
    start_field = bspline_v1.BSplineDisplacement.from_json(live_before["deformation"]["field"])
    enabled = acc.evaluate(client, r"""(() => {
      const edit=[...document.querySelectorAll('.deformation-controls label')].find(l=>l.textContent.trim().startsWith('Edit'));
      if(!edit) return false; const box=edit.querySelector('input'); if(!box.checked) box.click(); return box.checked; })()""")
    if not enabled:
        return {"error": "no Edit control"}
    time.sleep(0.5)
    anchors = acc.dom_geometry(client)["anchors"]
    xy = anchors[0]
    cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
    knots = [k for k in knot_handles(client) if xy["left"] < k["x"] < xy["left"] + xy["width"]
             and xy["top"] < k["y"] < xy["top"] + xy["height"]]
    knot = min(knots, key=lambda k: (k["x"] - cx) ** 2 + (k["y"] - cy) ** 2)
    title_prefix = knot["title"].split("|")[0].strip()
    dx, dy = 260.0, -170.0
    steps = 40
    track = []
    client.command("Input.dispatchMouseEvent", {"type": "mousePressed", "x": knot["x"], "y": knot["y"],
                                                  "button": "left", "buttons": 1, "clickCount": 1})
    for step in range(1, steps + 1):
        px, py = knot["x"] + dx * step / steps, knot["y"] + dy * step / steps
        client.command("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": px, "y": py,
                                                      "button": "left", "buttons": 1})
        time.sleep(1 / 60)
        if step in (steps // 2, steps):
            time.sleep(0.2)
            handle = next((k for k in knot_handles(client) if k["title"].startswith(title_prefix)), None)
            track.append({"step": step, "pointer": [px, py], "handle": handle and [handle["x"], handle["y"]],
                          "card": card_fold_state(client)})
    client.command("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": knot["x"] + dx,
                                                  "y": knot["y"] + dy, "button": "left", "buttons": 0,
                                                  "clickCount": 1})
    deadline = time.monotonic() + 20
    record = before
    while time.monotonic() < deadline:
        record = saved_record()
        if record and record["layer"]["deformation"]["revision"] != before_rev:
            break
        time.sleep(0.25)
    if not record or record["layer"]["deformation"]["revision"] == before_rev:
        return {"error": "clamped drag was not persisted", "track": track}
    saved = bspline_v1.BSplineDisplacement.from_json(record["layer"]["deformation"]["field"])
    changed = np.argwhere(np.abs(saved.ctrl - start_field.ctrl).max(axis=0) > 1e-6).tolist()
    diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
    canvas = canvas_image(client)
    panes = compare_panes(client, latest_presented(diagnostics), canvas, reference, target, channel,
                          window, saved, arguments.save_images, "after-clamped-drag")
    result: dict[str, Any] = dict(
        knot=knot, pointerDeltaCss=[dx, dy], track=track, cardAfter=card_fold_state(client),
        changedKnots=changed, savedReason=record.get("reason"),
        savedMaxJacobianEntry=saved.max_jacobian_entry(), limit=limit,
        changedControlUm=[float(v) for v in (saved.ctrl - start_field.ctrl)[:, changed[0][0], changed[0][1]]] if len(changed) == 1 else None,
        panes=panes,
    )
    # Server rule for API edits, issued from the browser's own session (same live layer).
    api = acc.evaluate(client, f"""(async () => {{
      const base='/v1/datasets/{q(arguments.primary)}';
      const scope=globalThis.__roztViewScope||'';
      const csrf=(document.cookie.split('; ').find(c=>c.startsWith('rozt_csrf='))||'').slice(10);
      const live=(await (await fetch(base+'/deformations',{{headers:{{'x-rozt-view':scope}}}})).json()).live.find(l=>l.datasetId==={json.dumps(arguments.instance)});
      const put=async field=>{{const r=await fetch(base+'/layers/'+live.layerId+'/deformation',{{method:'PUT',
        headers:{{'content-type':'application/json','x-rozt-view':scope,'x-rozt-csrf':csrf}},body:JSON.stringify({{field,reason:'acceptance api clamp'}})}});
        return {{status:r.status, body:await r.text()}};}};
      const field=live.deformation.field;
      const one=JSON.parse(JSON.stringify(field)); one.ctrl_um[0][1][1]+=50000;
      const two=JSON.parse(JSON.stringify(field)); two.ctrl_um[0][1][1]+=50000; two.ctrl_um[1][5][4]-=50000;
      const a=await put(two); const b=await put(one);
      let clampedField=null; try {{ clampedField=JSON.parse(b.body).find(l=>l.datasetId==={json.dumps(arguments.instance)}).deformation.field; }} catch(e) {{}}
      return {{multiKnot:{{status:a.status, body:a.body.slice(0,400)}}, singleKnot:{{status:b.status}}, clampedField}};
    }})()""", await_promise=True)
    clamped_field = api.pop("clampedField", None)
    if clamped_field:
        f = bspline_v1.BSplineDisplacement.from_json(clamped_field)
        api["singleKnot"]["maxJacobianEntry"] = f.max_jacobian_entry()
        api["singleKnot"]["knot11XUm"] = float(f.ctrl[0, 1, 1])
    result["api"] = api
    return result


def edit_actions_test(client, arguments, origin, reference, target, channel, window, field):
    """After a committed knot drag, press the layer card's Undo, Zero, Reset to file, Undo and
    Undo, and after each check the durable saved record and the re-rendered pixels against the
    grid the action must produce (original, zero, original, zero, original)."""
    original_doc = json.loads(pathlib.Path(
        http(origin, "GET", f"/v1/datasets/{q(arguments.instance)}/channels")[0]["sourcePath"]
    ).joinpath("bspline_displacement_v1.json").read_text())
    zero = json.loads(json.dumps(original_doc))
    zero["ctrl_um"] = [[[0.0 for _ in row] for row in plane] for plane in zero["ctrl_um"]]
    plan = [("Undo", original_doc), ("Zero", zero), ("Reset to file", original_doc),
            ("Undo", zero), ("Undo", original_doc), ("Redo", zero), ("Redo", original_doc)]

    def saved_record():
        records = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")["saved"]
        records = [r for r in records if r["layer"]["datasetId"] == arguments.instance]
        return records[-1] if records else None

    steps = []
    for action, expected_doc in plan:
        before = saved_record()
        before_rev = before and before["layer"]["deformation"]["revision"]
        pressed = acc.evaluate(client, press_js(action, ".deformation-controls"))
        state = {True: "clicked", False: "disabled"}.get(pressed, "missing")
        step: dict[str, Any] = {"action": action, "button": state}
        if state != "clicked":
            step["error"] = f"button {state}"
            steps.append(step)
            continue
        deadline = time.monotonic() + 20
        record = before
        while time.monotonic() < deadline:
            record = saved_record()
            if record and record["layer"]["deformation"]["revision"] != before_rev:
                break
            time.sleep(0.25)
        if not record or record["layer"]["deformation"]["revision"] == before_rev:
            step["error"] = "action was not persisted"
            steps.append(step)
            continue
        saved = np.asarray(record["layer"]["deformation"]["field"]["ctrl_um"], float)
        expected = bspline_v1.BSplineDisplacement.from_json(expected_doc)
        step.update(reason=record.get("reason"), origin=record["layer"]["deformation"].get("origin"),
                    savedMaxAbsDiffUm=float(np.abs(saved - expected.ctrl).max()))
        diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        scenes = latest_presented(diagnostics)
        canvas = canvas_image(client)
        tag = f"after-{len(steps)}-{action.lower().replace(' ', '-')}"
        step["panes"] = compare_panes(client, scenes, canvas, reference, target, channel, window,
                                      expected, arguments.save_images, tag)
        step["undoEnabledAfter"] = acc.evaluate(client, r"""(() => {
          const b=[...document.querySelectorAll('.deformation-controls button')]
            .find(x=>x.textContent.trim()==='Undo'); return b ? !b.disabled : null; })()""")
        steps.append(step)
    return steps


def drag_test(client, arguments, origin, reference, target, channel, window, field):
    """Turn on knot editing through the public layer card, drag one XY knot, and verify the
    committed grid (durable export), the knot solve, and the re-rendered pixels."""
    before = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")
    enabled = acc.evaluate(client, r"""(() => {
      const labels=[...document.querySelectorAll('.deformation-controls label')];
      const edit=labels.find(l=>l.textContent.trim().startsWith('Edit'));
      if(!edit) return false; const box=edit.querySelector('input');
      if(!box.checked) box.click(); return box.checked; })()""")
    if not enabled:
        return {"error": "no Edit control"}
    time.sleep(0.5)
    knots = knot_handles(client)
    if not knots:
        return {"error": "no knot handles rendered"}
    # The XY pane is the first raw-plane anchor; pick the knot nearest its centre.
    anchors = acc.dom_geometry(client)["anchors"]
    xy = anchors[0]
    cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
    inside = [k for k in knots if xy["left"] < k["x"] < xy["left"] + xy["width"]
              and xy["top"] < k["y"] < xy["top"] + xy["height"]]
    knot = min(inside or knots, key=lambda k: (k["x"] - cx) ** 2 + (k["y"] - cy) ** 2)
    dx, dy = arguments.drag_delta
    timings = []
    client.command("Input.dispatchMouseEvent", {"type": "mousePressed", "x": knot["x"], "y": knot["y"],
                                                  "button": "left", "buttons": 1, "clickCount": 1})
    steps = 30
    for step in range(1, steps + 1):
        t0 = time.monotonic()
        client.command("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": knot["x"] + dx * step / steps,
                                                      "y": knot["y"] + dy * step / steps,
                                                      "button": "left", "buttons": 1})
        timings.append(time.monotonic() - t0)
        time.sleep(1 / 60)
    client.command("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": knot["x"] + dx, "y": knot["y"] + dy,
                                                  "button": "left", "buttons": 0, "clickCount": 1})
    deadline = time.monotonic() + 20
    after = before
    while time.monotonic() < deadline:
        after = http(origin, "GET", f"/v1/datasets/{q(arguments.primary)}/deformations")
        if after["saved"] and after["saved"] != before["saved"]:
            break
        time.sleep(0.25)
    saved = [r for r in after["saved"] if r["layer"]["datasetId"] == arguments.instance]
    if not saved:
        return {"error": "edit was not persisted", "knot": knot}
    edited = saved[-1]["layer"]["deformation"]["field"]
    new_field = bspline_v1.BSplineDisplacement.from_json(edited)
    changed = np.argwhere(np.abs(new_field.ctrl - field.ctrl).max(axis=0) > 1e-6)
    diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
    scenes = latest_presented(diagnostics)
    canvas = canvas_image(client)
    panes = compare_panes(client, scenes, canvas, reference, target, channel, window, new_field,
                          arguments.save_images, "after-drag")
    stale = compare_panes(client, scenes, canvas, reference, target, channel, window, field,
                          None, "stale")
    frames = diagnostics.get("frames", [])[-120:]
    latency = [f["inputToPresentMs"] for f in frames if f.get("inputToPresentMs") is not None]
    submit = [f["submitCpuMs"] for f in frames if f.get("submitCpuMs") is not None]
    pct = lambda values, p: float(np.percentile(values, p)) if values else None
    return dict(
        knot=knot, pointerDeltaCss=[dx, dy], changedKnots=changed.tolist(),
        savedMaxJacobianEntry=new_field.max_jacobian_entry(),
        savedRevision=saved[-1]["layer"]["deformation"]["revision"],
        savedReason=saved[-1].get("reason"),
        maxControlChangeUm=float(np.abs(new_field.ctrl - field.ctrl).max()),
        panes=panes,
        staleFieldControl=[p["displaced"] for p in stale],
        inputToPresentMsP50=pct(latency, 50), inputToPresentMsP95=pct(latency, 95),
        submitCpuMsP95=pct(submit, 95),
        warpFieldUploads=diagnostics.get("warpFieldUploads"),
        warpVolumeUploads=diagnostics.get("warpVolumeUploads"),
        transportWarp={k: v for k, v in (diagnostics.get("transport") or {}).items() if k.startswith("warp")},
    )


def wait_for_warp(client: browser.DevTools, timeout: float) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last: dict[str, Any] = {}
    while time.monotonic() < deadline:
        last = acc.wait_for_renderer_quiescence(client, 3, max(1.0, deadline - time.monotonic()))
        if any(scene.get("warpTiles", 0) > 0 for scene in latest_presented(last)) and \
                int(last.get("warpVolumeUploads", 0)) > 0:
            # One more quiet period so every warped box is resident.
            return acc.wait_for_renderer_quiescence(client, 3, max(1.0, deadline - time.monotonic()))
        time.sleep(0.2)
    last["timedOutWaitingForWarp"] = True
    return last


def interaction_benchmark(client: browser.DevTools, arguments: argparse.Namespace) -> dict[str, Any]:
    """Drag-pan and wheel-zoom the first pane; report renderer frame cadence and CPU cost."""
    geometry = acc.dom_geometry(client)
    anchors = geometry.get("anchors", [])
    if not anchors:
        return {"error": "no anchors"}
    anchor = anchors[0]
    cx = anchor["left"] + anchor["width"] / 2
    cy = anchor["top"] + anchor["height"] / 2
    before = acc.copy_diagnostics(client)
    frames_before = len(before.get("frames", []))
    t0 = time.monotonic()
    client.command("Input.dispatchMouseEvent", {"type": "mousePressed", "x": cx, "y": cy,
                                                  "button": "left", "buttons": 1, "clickCount": 1})
    for step in range(60):
        dx = 120 * math.sin(step / 60 * math.pi * 2)
        client.command("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": cx + dx, "y": cy + dx / 3,
                                                      "button": "left", "buttons": 1})
        time.sleep(1 / 60)
    client.command("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": cx, "y": cy,
                                                  "button": "left", "buttons": 0, "clickCount": 1})
    for step in range(20):
        client.command("Input.dispatchMouseEvent", {"type": "mouseWheel", "x": cx, "y": cy,
                                                      "deltaX": 0, "deltaY": -60 if step < 10 else 60})
        time.sleep(1 / 30)
    elapsed = time.monotonic() - t0
    time.sleep(1.0)
    after = acc.copy_diagnostics(client)
    frames = after.get("frames", [])[-120:]
    submit = [f["submitCpuMs"] for f in frames if f.get("submitCpuMs") is not None]
    gaps = [f["gapMs"] for f in frames if f.get("gapMs") is not None]
    latency = [f["inputToPresentMs"] for f in frames if f.get("inputToPresentMs") is not None]
    pct = lambda values, p: float(np.percentile(values, p)) if values else None
    return dict(
        seconds=elapsed,
        frames=len(frames),
        submitCpuMsP50=pct(submit, 50), submitCpuMsP95=pct(submit, 95),
        frameGapMsP50=pct(gaps, 50), frameGapMsP95=pct(gaps, 95),
        inputToPresentMsP50=pct(latency, 50), inputToPresentMsP95=pct(latency, 95),
        gpuSamplesMs=after.get("gpuSamplesMs", [])[-20:],
        warpVolumeUploadsDelta=int(after.get("warpVolumeUploads", 0)) - int(before.get("warpVolumeUploads", 0)),
        textureUploadsDelta=int(after.get("textureUploads", 0)) - int(before.get("textureUploads", 0)),
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    parser.add_argument("--primary", required=True)
    parser.add_argument("--instance", required=True)
    parser.add_argument("--chromium")
    parser.add_argument("--chromium-arg", action="append", default=[])
    parser.add_argument("--hardware", action="store_true")
    parser.add_argument("--width", type=int, default=1600)
    parser.add_argument("--height", type=int, default=1000)
    parser.add_argument("--dpr", type=float, default=1.0)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--interaction", action="store_true")
    parser.add_argument("--drag", action="store_true")
    parser.add_argument("--drag-delta", type=float, nargs=2, default=[25.0, -15.0],
                        help="CSS px pointer movement of --drag (the default exceeds the fold limit)")
    parser.add_argument("--expect-unclamped", action="store_true",
                        help="--drag stays within the fold limit: it must not be clamped")
    parser.add_argument("--ribbon-check", action="store_true",
                        help="Deform tab: layer picker, card link, display options, Add field")
    parser.add_argument("--levels-test", action="store_true",
                        help="Refine region, fine and coarse knot drags, Merge (preview, apply), Undo, Remove")
    parser.add_argument("--volume-test", action="store_true",
                        help="three-axis fields: Add z knots, handles in every pane, XZ knot drag, Undo")
    parser.add_argument("--grid-test", action="store_true",
                        help="Refine x2, Coarsen x2 (preview, cancel, apply), Extend, Crop, Undo")
    parser.add_argument("--refit-test", action="store_true",
                        help="Refit rigid on the loaded field (use --field with a mostly rigid field)")
    parser.add_argument("--rigid-test", action="store_true",
                        help="whole-layer routing to the rigid placement, combined commits, undo/redo")
    parser.add_argument("--select-test", action="store_true",
                        help="knot selection, gizmo translate/rotate, fold-limited motion, Rotate menu, A/Alt+A/Esc, falloff")
    parser.add_argument("--clamp-test", action="store_true",
                        help="drag a knot far beyond the fold limit and check the clamp (UI and server)")
    parser.add_argument("--expect-exceeds", action="store_true",
                        help="the loaded field exceeds the fold limit: the card must mark it")
    parser.add_argument("--edit-actions", action="store_true",
                        help="after --drag, test the layer card's Undo, Zero and Reset to file")
    parser.add_argument("--zoom", type=float, default=1.0)
    parser.add_argument("--screenshot")
    parser.add_argument("--oracle-primary", action="store_true",
                        help="regression: compare the undisplaced reference layer (native tile path)")
    parser.add_argument("--tint", type=float, default=0.0)
    parser.add_argument("--show-primary", action="store_true",
                        help="keep the reference visible (screenshots only; pixel oracle needs it hidden)")
    parser.add_argument("--save-images")
    parser.add_argument("--cut-z", type=int, default=None, help="reference z slice for the XY pane")
    parser.add_argument("--field", help="bspline_displacement_v1 JSON to put into the shared view")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    report = run(arguments)
    pathlib.Path(arguments.report).write_text(json.dumps(report, indent=1, default=str))
    for pane in report.get("panes", []):
        print(pane["pane"], pane["semantic"]["plane"], "level", pane["layerLevel"],
              "displaced", json.dumps(pane["displaced"]),
              "control", json.dumps(pane["undisplacedControl"]))
    print("gpu", json.dumps(report.get("gpu")))
    if report.get("interaction"):
        print("interaction", json.dumps(report["interaction"]))
    print("PROBLEMS" if report["problems"] else "PASS", report["problems"])
    return 1 if report["problems"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
