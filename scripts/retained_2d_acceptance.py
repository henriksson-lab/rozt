#!/usr/bin/env python3
"""Collect retained-2D browser acceptance artifacts through Chrome DevTools.

This is the maintained counterpart of the narrow cache/fault regression.  It opens a
fresh browser profile for every dataset/DPR case, waits for raw planes to settle,
captures renderer and transport diagnostics, samples every registered 2D pane, drives
warm zoom commands, and forces WebGL context loss/restoration without a follow-up user
gesture.  Results are written as raw JSON so performance failures can be diagnosed
rather than reduced to a pass/fail summary.

Correctness runs are useful under headless/software rendering.  Timing gates are only
authoritative when the renderer reports a non-software unmasked GPU.  Pass
``--require-hardware`` for an acceptance run that must reject SwiftShader/llvmpipe or
an unidentified GPU.

Requires Chromium/Chrome, ``websocket-client`` and Pillow.  It reuses the CDP process
and request accounting in ``browser_fetch_regression.py``; no browser driver is used.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import math
import pathlib
import statistics
import subprocess
import time
import urllib.parse
from dataclasses import dataclass
from typing import Any

import browser_fetch_regression as browser

try:
    from PIL import Image, ImageStat, ImageChops
except ImportError as error:  # pragma: no cover - environment diagnostic
    raise SystemExit("retained 2D acceptance needs Pillow ('PIL')") from error


DEFAULT_CASES = (
    "single-xy=2079_R1",
    "orthogonal-server-3d=bjorn-2466-center",
    "track-heavy=aftab-ROW1_KIN_30min_Calcium_assay_Aftab_20250226-ome-zarr-A-1-0",
    "transformed-multichannel=teresa::ds_0020b5d2f1392fba4416665a7f86b26851434b7212397805e1093bf270dd17dc",
)
DEFAULT_PYRAMID_DATASET = "2079_R1"
DEFAULT_FAULT_DATASET = "bjorn-2466-center"
DEFAULT_TRACK_DATASET = (
    "aftab-ROW1_KIN_30min_Calcium_assay_Aftab_20250226-ome-zarr-A-1-0"
)
DEFAULT_ANALYSIS_COLLECTION = "nedal-all-features-pca"
SOFTWARE_RENDERER_MARKERS = ("swiftshader", "llvmpipe", "software", "lavapipe")
# The renderer-diagnostics pane command is a debug tool (`debug` in the page URL). The viewer
# rewrites its URL while it loads (e.g. a shared view or dataset becomes `?dataset=...`), so keep
# the flag on every history update.
KEEP_DEBUG_FLAG = r"""(() => {
  for (const name of ['replaceState', 'pushState']) {
    const original = history[name].bind(history);
    history[name] = (state, title, url) => {
      if (url != null) {
        url = String(url);
        if (!/[?&]debug(=|&|$)/.test(url)) url += (url.includes('?') ? '&' : '?') + 'debug';
      }
      return original(state, title, url);
    };
  }
})();"""


@dataclass(frozen=True)
class CaseSpec:
    name: str
    dataset: str
    shared_view: str | None = None

    def navigation_url(self, origin: str) -> str:
        if self.shared_view is not None:
            return f"{origin}/?sharedView={urllib.parse.quote(self.shared_view)}&debug"
        return f"{origin}/?dataset={urllib.parse.quote(self.dataset)}&debug"

    @property
    def browser_webgpu(self) -> bool:
        return self.name == "browser-webgpu-3d" or self.name.endswith("-browser-webgpu")


def parse_case(value: str) -> CaseSpec:
    name, separator, dataset = value.partition("=")
    if not separator:
        return CaseSpec(value, value)
    if not name or not dataset:
        raise argparse.ArgumentTypeError("case must be NAME=DATASET")
    return CaseSpec(name, dataset)


def parse_shared_view(value: str) -> CaseSpec:
    name, separator, identifier = value.partition("=")
    if not separator or not name or not identifier.startswith("sv_") or not identifier[3:].isalnum():
        raise argparse.ArgumentTypeError("shared view must be NAME=sv_ID")
    return CaseSpec(name, "", shared_view=identifier)


def evaluate(client: browser.DevTools, expression: str, *, await_promise: bool = False) -> Any:
    result = client.command(
        "Runtime.evaluate",
        {
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": True,
            "userGesture": True,
        },
    )
    remote = result.get("result", {})
    if not isinstance(remote, dict):
        raise RuntimeError(f"Runtime.evaluate returned malformed result: {result!r}")
    if remote.get("subtype") == "error":
        raise RuntimeError(str(remote.get("description", remote)))
    return remote.get("value")


def wait_until_ready(client: browser.DevTools, timeout_seconds: float) -> dict[str, Any]:
    deadline = time.monotonic() + timeout_seconds
    last: dict[str, Any] = {}
    expression = r"""(() => {
      const canvases=[...document.querySelectorAll('.plane-workspace-canvas')];
      const anchors=[...document.querySelectorAll('.raw-plane-anchor')].filter(anchor => {
        const r=anchor.getBoundingClientRect(); const s=getComputedStyle(anchor);
        return r.width>0 && r.height>0 && s.display!=='none' && s.visibility!=='hidden';
      });
      const statuses=[...document.querySelectorAll('.raw-plane-status')];
      return {
        ready: canvases.length===1 && anchors.length>0 &&
          canvases.every(canvas=>canvas.width>0&&canvas.height>0) && statuses.length===0,
        canvasCount: canvases.length, anchorCount: anchors.length,
        statuses: statuses.map(node=>(node.textContent||'').trim()),
        terminal: statuses.some(node=>node.classList.contains('raw-plane-error')),
        viewport: [innerWidth,innerHeight,devicePixelRatio]
      };
    })()"""
    while time.monotonic() < deadline:
        value = evaluate(client, expression)
        if isinstance(value, dict):
            last = value
            if value.get("ready") or value.get("terminal"):
                return value
        time.sleep(0.05)
    last["timedOut"] = True
    return last


def copy_diagnostics(client: browser.DevTools) -> dict[str, Any]:
    expression = r"""new Promise(resolve => {
      globalThis.__roztAcceptanceClipboard='';
      const details=[...document.querySelectorAll('.pane.ortho details.pane-menu, .image-pane-core details.pane-menu')][0];
      if(!details){ resolve({__error:'no retained pane menu'}); return; }
      details.open=true;
      const button=[...details.querySelectorAll('button')]
        .find(node=>(node.textContent||'').includes('Copy renderer diagnostics'));
      if(!button){ resolve({__error:'no renderer diagnostics command'}); return; }
      button.click();
      const deadline=performance.now()+1500;
      const poll=()=>{
        const text=globalThis.__roztAcceptanceClipboard;
        if(text){
          details.open=false;
          try { resolve(JSON.parse(text)); }
          catch(error){ resolve({__error:String(error),__clipboard:text}); }
        } else if(performance.now()>=deadline) {
          details.open=false;
          resolve({__error:'renderer diagnostics clipboard timed out'});
        } else { setTimeout(poll,10); }
      };
      poll();
    })"""
    value = evaluate(client, expression, await_promise=True)
    if not isinstance(value, dict):
        raise RuntimeError(f"renderer diagnostics were not an object: {value!r}")
    if value.get("__error"):
        raise RuntimeError(str(value["__error"]))
    return value


def wait_for_presented_planes(
    client: browser.DevTools, required_panes: int, timeout_seconds: float
) -> dict[str, Any]:
    """Wait for renderer evidence, not merely absence of a loading-status element."""
    deadline = time.monotonic() + timeout_seconds
    last: dict[str, Any] = {}
    while time.monotonic() < deadline:
        last = copy_diagnostics(client)
        if any(
            len(frame.get("presentedScenes", [])) >= required_panes
            and int(frame.get("textures", 0)) > 0
            for frame in last.get("frames", [])
        ):
            return last
        time.sleep(0.05)
    last["timedOutWaitingForPresentedPlanes"] = required_panes
    return last


def wait_for_renderer_quiescence(
    client: browser.DevTools,
    required_panes: int,
    timeout_seconds: float,
    quiet_seconds: float = 0.75,
) -> dict[str, Any]:
    """Replace the old fixed sleep with observed completion of startup refinement."""
    deadline = time.monotonic() + timeout_seconds
    stable_since = time.monotonic()
    prior: tuple[Any, ...] | None = None
    last: dict[str, Any] = {}
    while time.monotonic() < deadline:
        last = copy_diagnostics(client)
        transport = last.get("transport", {})
        signature = (
            len(client.source_requests),
            int(last.get("textureUploads", 0)),
            int(last.get("sceneInstalls", 0)),
            int(transport.get("replies", 0)),
            int(transport.get("planBuilds", 0)),
            int(transport.get("tileDescriptorAllocations", 0)),
            int(last.get("cpuCache", {}).get("totalBytes", 0)),
        )
        if signature != prior:
            prior = signature
            stable_since = time.monotonic()
        presented = any(
            len(frame.get("presentedScenes", [])) >= required_panes
            and int(frame.get("textures", 0)) > 0
            for frame in last.get("frames", [])
        )
        if presented and time.monotonic() - stable_since >= quiet_seconds:
            return last
        time.sleep(0.1)
    last["timedOutWaitingForQuiescence"] = True
    return last


def pane_pixels_are_visible(pixels: dict[str, Any]) -> bool:
    samples = pixels.get("samples", [])
    return bool(samples) and all(
        sample.get("scientificNonuniform")
        and (
            float(sample.get("visibleScientificMismatchFraction", 1.0)) <= 0.5
            or float(sample.get("visibleScientificMeanAbsDelta", 255.0)) <= 12.0
        )
        for sample in samples
    )


def wait_for_visible_scientific_pixels(
    client: browser.DevTools, timeout_seconds: float
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout_seconds
    last: dict[str, Any] = {}
    while time.monotonic() < deadline:
        last = capture_pane_pixels(client)
        if pane_pixels_are_visible(last):
            return last
        time.sleep(0.2)
    last["timedOutWaitingForVisibleScientificPixels"] = True
    return last


def dom_geometry(client: browser.DevTools) -> dict[str, Any]:
    expression = r"""(() => {
      const rectangle=node=>{const r=node.getBoundingClientRect();return {
        left:r.left,top:r.top,width:r.width,height:r.height,
        pane:node.dataset.plane||node.closest('.pane')?.querySelector('.pane-title')?.textContent?.trim()||null
      }};
      const canvases=[...document.querySelectorAll('.plane-workspace-canvas')];
      const anchors=[...document.querySelectorAll('.raw-plane-anchor')]
        .filter(node=>{const r=node.getBoundingClientRect();return r.width>0&&r.height>0;});
      return {
        viewport:[innerWidth,innerHeight,devicePixelRatio],
        canvases:canvases.map(node=>({...rectangle(node),backing:[node.width,node.height]})),
        anchors:anchors.map(rectangle)
      };
    })()"""
    value = evaluate(client, expression)
    if not isinstance(value, dict):
        raise RuntimeError("DOM geometry was not an object")
    return value


def capture_pane_pixels(client: browser.DevTools) -> dict[str, Any]:
    geometry = dom_geometry(client)
    def screenshot() -> Image.Image:
        encoded = client.command(
            "Page.captureScreenshot", {"format": "png", "fromSurface": True}
        ).get("data")
        if not isinstance(encoded, str):
            raise RuntimeError("Page.captureScreenshot did not return PNG data")
        return Image.open(io.BytesIO(base64.b64decode(encoded))).convert("RGB")

    image = screenshot()
    # Read the shared compositor itself. Mutating DOM visibility to expose the canvas perturbed
    # compositor/layout timing and could turn repeated probes into the very blank frame they were
    # meant to detect. `preserveDrawingBuffer` is part of this renderer's contract, so a canvas PNG
    # is a stable, non-mutating scientific reference independent of UI chrome.
    scientific_data_url = evaluate(
        client,
        "document.querySelector('.plane-workspace-canvas')?.toDataURL('image/png')||''",
    )
    scientific_image = None
    if isinstance(scientific_data_url, str) and scientific_data_url.startswith("data:image/png;base64,"):
        scientific_image = Image.open(
            io.BytesIO(base64.b64decode(scientific_data_url.split(",", 1)[1]))
        ).convert("RGB")
    canvas_geometry = next(iter(geometry.get("canvases", [])), None)
    viewport = geometry.get("viewport", [image.width, image.height, 1])
    css_width = max(float(viewport[0]), 1.0)
    css_height = max(float(viewport[1]), 1.0)
    scale_x = image.width / css_width
    scale_y = image.height / css_height
    samples = []
    for index, rectangle in enumerate(geometry.get("anchors", [])):
        left = max(0, math.floor(float(rectangle["left"]) * scale_x))
        top = max(0, math.floor(float(rectangle["top"]) * scale_y))
        right = min(
            image.width,
            math.ceil((float(rectangle["left"]) + float(rectangle["width"])) * scale_x),
        )
        bottom = min(
            image.height,
            math.ceil((float(rectangle["top"]) + float(rectangle["height"])) * scale_y),
        )
        crop = image.crop((left, top, right, bottom))
        if scientific_image is not None and isinstance(canvas_geometry, dict):
            canvas_css_width = max(float(canvas_geometry.get("width", 0)), 1.0)
            canvas_css_height = max(float(canvas_geometry.get("height", 0)), 1.0)
            canvas_scale_x = scientific_image.width / canvas_css_width
            canvas_scale_y = scientific_image.height / canvas_css_height
            scientific_left = max(
                0,
                math.floor(
                    (float(rectangle["left"]) - float(canvas_geometry.get("left", 0)))
                    * canvas_scale_x
                ),
            )
            scientific_top = max(
                0,
                math.floor(
                    (float(rectangle["top"]) - float(canvas_geometry.get("top", 0)))
                    * canvas_scale_y
                ),
            )
            scientific_right = min(
                scientific_image.width,
                math.ceil(
                    (
                        float(rectangle["left"])
                        + float(rectangle["width"])
                        - float(canvas_geometry.get("left", 0))
                    )
                    * canvas_scale_x
                ),
            )
            scientific_bottom = min(
                scientific_image.height,
                math.ceil(
                    (
                        float(rectangle["top"])
                        + float(rectangle["height"])
                        - float(canvas_geometry.get("top", 0))
                    )
                    * canvas_scale_y
                ),
            )
            scientific_crop = scientific_image.crop(
                (scientific_left, scientific_top, scientific_right, scientific_bottom)
            )
            if scientific_crop.size != crop.size and crop.width and crop.height:
                scientific_crop = scientific_crop.resize(crop.size, Image.Resampling.NEAREST)
        else:
            scientific_crop = Image.new("RGB", crop.size, (0, 0, 0))
        probe = crop.resize((32, 32), Image.Resampling.BILINEAR) if crop.width and crop.height else crop
        extrema = crop.getextrema() if crop.width and crop.height else ((0, 0),) * 3
        mean = ImageStat.Stat(crop).mean if crop.width and crop.height else [0.0] * 3
        nonuniform = any(high - low >= 2 for low, high in extrema)
        scientific_extrema = (
            scientific_crop.getextrema() if scientific_crop.width and scientific_crop.height else ((0, 0),) * 3
        )
        scientific_mean = (
            ImageStat.Stat(scientific_crop).mean
            if scientific_crop.width and scientific_crop.height
            else [0.0] * 3
        )
        scientific_nonuniform = any(high - low >= 2 for low, high in scientific_extrema)
        inset = min(12, crop.width // 8, crop.height // 8)
        core_box = (inset, inset, crop.width - inset, crop.height - inset)
        visible_core = crop.crop(core_box)
        scientific_core = scientific_crop.crop(core_box)
        # Compute exactly the same maximum-channel pixel error in Pillow rather than
        # Python's per-pixel loop, which dominated the DPR-2 time-to-image measurement.
        difference = ImageChops.difference(visible_core, scientific_core)
        red, green, blue = difference.split()
        histogram = ImageChops.lighter(ImageChops.lighter(red, green), blue).histogram()
        count = sum(histogram)
        mismatch_fraction = sum(histogram[9:]) / count if count else 1.0
        mean_abs_delta = sum(value * frequency for value, frequency in enumerate(histogram)) / count if count else 255.0
        samples.append(
            {
                "index": index,
                "pane": rectangle.get("pane"),
                "cssRect": rectangle,
                "pixelRect": [left, top, right, bottom],
                "extrema": extrema,
                "mean": mean,
                "nonuniform": nonuniform,
                "scientificExtrema": scientific_extrema,
                "scientificMean": scientific_mean,
                "scientificNonuniform": scientific_nonuniform,
                "visibleScientificMismatchFraction": mismatch_fraction,
                "visibleScientificMeanAbsDelta": mean_abs_delta,
                "sha256": hashlib.sha256(crop.tobytes()).hexdigest(),
                "scientificSha256": hashlib.sha256(scientific_crop.tobytes()).hexdigest(),
                "probeRgb32": base64.b64encode(probe.tobytes()).decode("ascii"),
            }
        )
    return {
        "geometry": geometry,
        "screenshotSize": [image.width, image.height],
        "samples": samples,
    }


def enable_browser_webgpu_volume(
    client: browser.DevTools, timeout_seconds: float
) -> dict[str, Any]:
    """Select the public WebGPU renderer and prove its mixed-layout surface is live.

    The renderer is chosen in the View ribbon's "3D renderer" select (Server / WebGPU), the
    control a user operates; the driver picks its WebGPU option and sends the change event.
    """
    find_control = r"""(()=>[...document.querySelectorAll('select[aria-label="3D renderer"]')]
          .find(node=>{const r=node.getBoundingClientRect();return node.isConnected&&!node.disabled&&r.width>0&&r.height>0;}))()"""
    preflight = evaluate(
        client,
        r"""(async () => {
          const view=[...document.querySelectorAll('button.ribbon-tab')]
            .find(node=>(node.textContent||'').trim()==='View');
          if(view) view.click();
          await new Promise(resolve=>requestAnimationFrame(()=>resolve()));
          const candidates=[...document.querySelectorAll('select[aria-label="3D renderer"]')];
          const summary=candidates.map(node=>{const r=node.getBoundingClientRect();return {
            connected:node.isConnected,disabled:node.disabled,left:r.left,top:r.top,width:r.width,
            height:r.height,value:node.value,
            options:[...node.options].map(option=>[option.value,(option.textContent||'').trim()]),
            group:node.closest('.ribbon-group')?.textContent?.trim()||''};});
          const control=FIND_CONTROL();
          const option=control&&[...control.options].find(node=>(node.textContent||'').trim()==='WebGPU');
          if(!control||!option) return {error:'no visible public WebGPU renderer control',candidates:summary};
          globalThis.__roztWebgpuErrors=[];
          if(!globalThis.__roztWebgpuConsoleWrapped){
            const original=console.error.bind(console);
            console.error=(...values)=>{
              globalThis.__roztWebgpuErrors.push(values.map(String).join(' '));
              original(...values);
            };
            globalThis.__roztWebgpuConsoleWrapped=true;
          }
          let adapterGranted=false, adapterError=null;
          try { adapterGranted=!!(await navigator.gpu?.requestAdapter()); }
          catch(error) { adapterError=String(error); }
          return {candidates:summary,webgpuApi:!!navigator.gpu,adapterGranted,adapterError,
            optionValue:option.value};
        })()""".replace("FIND_CONTROL()", find_control),
        await_promise=True,
    )
    action = dict(preflight) if isinstance(preflight, dict) else {"error": "invalid preflight"}
    option_value = action.get("optionValue")
    click_attempts = 0
    if isinstance(option_value, str) and option_value:
        for _ in range(5):
            click_attempts += 1
            state = evaluate(
                client,
                r"""(() => {const control=FIND_CONTROL();
                  if(control&&control.value!==OPTION){control.value=OPTION;
                    control.dispatchEvent(new Event('change',{bubbles:true}));}
                  return {};})()""".replace("FIND_CONTROL()", find_control).replace(
                    "OPTION", json.dumps(option_value)
                ),
            )
            time.sleep(0.1)
            state = evaluate(
                client,
                r"""(() => {const control=FIND_CONTROL();return {
                  activeAfterClick:control?.value===OPTION,
                  backendAfterClick:document.querySelector('.pane.volume')?.dataset.surfaceBackend||'',
                  browserRenderStatus:document.querySelector('.pane.volume')?.dataset.browserRenderStatus||'',
                  statusAfterClick:document.querySelector('.status-bar')?.textContent?.trim()||''};})()""".replace(
                    "FIND_CONTROL()", find_control
                ).replace("OPTION", json.dumps(option_value)),
            )
            if isinstance(state, dict):
                action.update(state)
                if state.get("activeAfterClick") and state.get("backendAfterClick") == "BrowserWebGpuVolume":
                    break
    action.update({"clicked": click_attempts > 0, "clickAttempts": click_attempts})
    deadline = time.monotonic() + timeout_seconds
    last: dict[str, Any] = {}
    expression = r"""(() => {
      const pane=[...document.querySelectorAll('.pane.volume')].find(node=>{
        const r=node.getBoundingClientRect(); const s=getComputedStyle(node);
        return r.width>0&&r.height>0&&s.display!=='none'&&s.visibility!=='hidden';
      });
      const workspace=document.querySelector('.plane-workspace-canvas');
      if(!pane||!workspace) return {ready:false,error:'mixed workspace surface is absent'};
      const canvas=[...pane.querySelectorAll('canvas.pane-canvas')].find(node=>{
        const r=node.getBoundingClientRect(); return !node.hidden&&r.width>0&&r.height>0;
      });
      const rectangle=node=>{const r=node.getBoundingClientRect();return {
        left:r.left,top:r.top,width:r.width,height:r.height
      }};
      const canvasRect=canvas?.getBoundingClientRect();
      const presented=!!canvas&&canvasRect.width>0&&canvasRect.height>0&&
        Math.abs(canvas.width-Math.round(canvasRect.width*devicePixelRatio))<=1&&
        Math.abs(canvas.height-Math.round(canvasRect.height*devicePixelRatio))<=1;
      const browserRenderStatus=pane.dataset.browserRenderStatus||'';
      return {
        ready:pane.dataset.surfaceBackend==='BrowserWebGpuVolume'&&
          browserRenderStatus==='Presented'&&presented&&
          !pane.querySelector('.pane-unrenderable'),
        backend:pane.dataset.surfaceBackend||'',
        browserRenderStatus,
        layoutRevision:pane.dataset.layoutRevision||'',
        layoutRect:pane.dataset.surfaceRect||'',
        paneRect:rectangle(pane), workspaceRect:rectangle(workspace),
        canvas:canvas?{...rectangle(canvas),backing:[canvas.width,canvas.height]}:null,
        shared2dCanvases:document.querySelectorAll('.plane-workspace-canvas').length,
        visible2dAnchors:[...document.querySelectorAll('.raw-plane-anchor')].filter(node=>{
          const r=node.getBoundingClientRect();return r.width>0&&r.height>0;
        }).length,
        error:pane.querySelector('.pane-unrenderable')?.textContent?.trim()||
          (browserRenderStatus.startsWith('Failed')?browserRenderStatus:null),
        status:document.querySelector('.status-bar')?.textContent?.trim()||'',
        webgpuErrors:globalThis.__roztWebgpuErrors||[],
        dpr:devicePixelRatio
      };
    })()"""
    while time.monotonic() < deadline:
        value = evaluate(client, expression)
        if isinstance(value, dict):
            last = value
            if value.get("ready"):
                break
            if value.get("error"):
                break
        time.sleep(0.05)
    else:
        last["timedOut"] = True

    pixels: dict[str, Any] = {}
    if last.get("ready") and isinstance(last.get("canvas"), dict):
        encoded = client.command(
            "Page.captureScreenshot", {"format": "png", "fromSurface": True}
        ).get("data")
        if isinstance(encoded, str):
            image = Image.open(io.BytesIO(base64.b64decode(encoded))).convert("RGB")
            rect = last["canvas"]
            scale_x = image.width / max(float(evaluate(client, "innerWidth")), 1.0)
            scale_y = image.height / max(float(evaluate(client, "innerHeight")), 1.0)
            left = max(0, math.floor(float(rect["left"]) * scale_x))
            top = max(0, math.floor(float(rect["top"]) * scale_y))
            right = min(image.width, math.ceil((float(rect["left"]) + float(rect["width"])) * scale_x))
            bottom = min(image.height, math.ceil((float(rect["top"]) + float(rect["height"])) * scale_y))
            crop = image.crop((left, top, right, bottom))
            extrema = crop.getextrema() if crop.width and crop.height else ((0, 0),) * 3
            pixels = {
                "pixelRect": [left, top, right, bottom],
                "extrema": extrema,
                "nonuniform": any(high - low >= 2 for low, high in extrema),
                "sha256": hashlib.sha256(crop.tobytes()).hexdigest(),
            }
    return {"action": action, "state": last, "pixels": pixels}


def source_semantics(request: dict[str, Any] | None) -> dict[str, Any] | None:
    """Semantic fields of a source-plane chunk request (content GET or session POST)."""
    if not request:
        return None
    body = browser.source_chunk_request(request)
    if not body:
        return None
    return {
        name: body.get(name)
        for name in (
            "route",
            "batchGeneration",
            "renderClient",
            "renderStream",
            "layerId",
            "source",
            "contentRevision",
            "level",
            "sourceIndex",
            "plane",
            "cut",
        )
    }


def content_revision(source_revision: Any) -> str:
    """`newvolim_protocol::source_content_revision`: the URL form of a source revision."""
    return str(source_revision).replace(";", ".")


def latest_presented_scene(
    diagnostics: dict[str, Any], plane: str
) -> dict[str, Any] | None:
    expected = plane.lower()
    for frame in reversed(diagnostics.get("frames", [])):
        scenes = frame.get("presentedScenes", [])
        panes: set[str] = set()
        for scene in scenes:
            pane = str(scene.get("pane", ""))
            if pane in panes:
                raise AssertionError(f"duplicate semantic scene for {pane}")
            panes.add(pane)
            semantic = scene.get("semantic") or {}
            if str(semantic.get("plane", "")).lower() == expected:
                return semantic
    return None


def semantic_matches_request(
    presented: dict[str, Any] | None, requested: dict[str, Any] | None
) -> bool:
    if not presented or not requested:
        return False
    source = requested.get("source") or {}
    # A content GET names the content revision instead of the publication and source revision.
    if requested.get("route") == "content":
        revision_matches = (
            content_revision(presented.get("sourceRevision")) == requested.get("contentRevision")
        )
    else:
        revision_matches = (
            presented.get("publication") == source.get("publication")
            and presented.get("sourceRevision") == source.get("sourceRevision")
        )
    return all(
        (
            presented.get("datasetId") == source.get("datasetId"),
            revision_matches,
            presented.get("plane") == requested.get("plane"),
            presented.get("timepoint") == source.get("timepoint"),
            presented.get("cut") == requested.get("cut"),
            presented.get("level") == requested.get("level"),
        )
    )


def dispatch_wheel(client: browser.DevTools, delta_y: float) -> dict[str, Any]:
    value = evaluate(
        client,
        rf"""(() => {{
          const pane=document.querySelector('.pane.ortho');
          if(!pane) return {{error:'no orthogonal pane'}};
          const rect=pane.getBoundingClientRect();
          const before=(pane.querySelector('.pane-zoom')?.textContent||'').trim();
          pane.dispatchEvent(new WheelEvent('wheel',{{
            deltaY:{delta_y},bubbles:true,cancelable:true,
            clientX:rect.left+rect.width/2,clientY:rect.top+rect.height/2
          }}));
          const after=(pane.querySelector('.pane-zoom')?.textContent||'').trim();
          return {{pane:(pane.querySelector('.pane-label')?.textContent||'').trim(),before,after}};
        }})()""",
    )
    return value if isinstance(value, dict) else {"error": repr(value)}


def dispatch_slice_step(client: browser.DevTools, key: str = "w") -> dict[str, Any]:
    value = evaluate(
        client,
        rf"""(() => {{
          const active=document.activeElement;
          if(active && ['INPUT','TEXTAREA','SELECT'].includes(active.tagName)) active.blur();
          document.dispatchEvent(new KeyboardEvent('keydown',{{key:{key!r},bubbles:true}}));
          document.dispatchEvent(new KeyboardEvent('keyup',{{key:{key!r},bubbles:true}}));
          return {{key:{key!r}}};
        }})()""",
    )
    return value if isinstance(value, dict) else {"error": repr(value)}


def pump_until(
    client: browser.DevTools,
    predicate: Any,
    timeout_seconds: float,
) -> bool:
    deadline = time.monotonic() + timeout_seconds
    while time.monotonic() < deadline:
        # A CDP command drains all preceding Network/Fetch events through DevTools.handle_event.
        evaluate(client, "performance.now()")
        if predicate():
            return True
        time.sleep(0.025)
    return predicate()


def latest_request_for_plane(
    requests: list[dict[str, Any]], plane: str
) -> tuple[dict[str, Any], dict[str, Any]] | None:
    expected = plane.lower()
    for request in reversed(requests):
        semantic = source_semantics(request)
        if semantic and str(semantic.get("plane", "")).lower() == expected:
            return request, semantic
    return None


def run_pyramid_transition(
    client: browser.DevTools,
    timeout_seconds: float,
    baseline_pixels: dict[str, Any],
) -> dict[str, Any]:
    """Cross a real source level and sample the retained front during replacement.

    This proves the compositor does not go blank around a different pyramid-level request.
    The renderer does not currently publish the presented front key to browser diagnostics, so
    source/cut/level tag compatibility is deliberately reported as unobservable here.
    """
    pane = str((baseline_pixels.get("samples") or [{}])[0].get("pane") or "XY")
    plane = pane.split()[0].lower()
    baseline = latest_request_for_plane(client.source_requests, plane)
    if baseline is None:
        return {"attempted": True, "error": f"no baseline source request for {plane}"}
    _, baseline_semantic = baseline
    baseline_diagnostics = copy_diagnostics(client)
    start = len(client.source_requests)
    response_start = len(client.api_responses)
    # A single ~4x zoom leaves a hysteresis band on an ordinary 2x pyramid. Sending one
    # command is important: repeated commands would legitimately supersede source-plan requests
    # and would test cancellation rather than a single boundary replacement.
    commands = [dispatch_wheel(client, -1400.0)]
    pump_until(client, lambda: len(client.source_requests) > start, min(timeout_seconds, 20.0))
    transition: tuple[dict[str, Any], dict[str, Any]] | None = None
    for request in client.source_requests[start:]:
        semantic = source_semantics(request)
        if (
            semantic
            and str(semantic.get("plane", "")).lower() == plane
            and semantic.get("level") != baseline_semantic.get("level")
        ):
            transition = (request, semantic)
            break
    in_flight_pixels = capture_pane_pixels(client)
    in_flight_diagnostics = copy_diagnostics(client)
    pump_until(
        client,
        lambda: any(
            browser.is_source_chunk_url(str(response.get("url", "")))
            and int(response.get("status", 0)) == 200
            for response in client.api_responses[response_start:]
        ),
        min(timeout_seconds, 15.0),
    )
    ready = wait_until_ready(client, min(timeout_seconds, 15.0))
    settled_pixels = capture_pane_pixels(client)
    settled_diagnostics = copy_diagnostics(client)
    reverse_start = len(client.source_requests)
    commands.append(dispatch_wheel(client, 1400.0))
    reverse_ready = wait_until_ready(client, min(timeout_seconds, 15.0))
    # Cache-only reverse replacement may not create a Network event. Give the retained scheduler
    # two paints, then prove the admitted semantic key rather than treating traffic as authority.
    pump_until(
        client,
        lambda: semantic_matches_request(
            latest_presented_scene(copy_diagnostics(client), plane), baseline_semantic
        ),
        min(timeout_seconds, 15.0),
    )
    reverse_pixels = capture_pane_pixels(client)
    reverse_diagnostics = copy_diagnostics(client)
    return {
        "attempted": True,
        "commands": commands,
        "baselineSemantic": baseline_semantic,
        "baselinePresentedSemantic": latest_presented_scene(baseline_diagnostics, plane),
        "requestedSemantic": transition[1] if transition else None,
        "crossedLevel": transition is not None,
        "inFlightPixels": in_flight_pixels,
        "inFlightPresentedSemantic": latest_presented_scene(in_flight_diagnostics, plane),
        "settled": ready,
        "settledPixels": settled_pixels,
        "settledPresentedSemantic": latest_presented_scene(settled_diagnostics, plane),
        "reverseReady": reverse_ready,
        "reversePixels": reverse_pixels,
        "reversePresentedSemantic": latest_presented_scene(reverse_diagnostics, plane),
        "reverseSourceRequestDelta": len(client.source_requests) - reverse_start,
        "presentedSemanticKeyObservable": True,
        "chunkOnlyDelayAvailable": False,
    }


def run_faulted_slice_refinement(
    client: browser.DevTools,
    timeout_seconds: float,
    baseline_pixels: dict[str, Any],
) -> dict[str, Any]:
    """Arm one warm 503, change XY cut, and sample the old front during its retry."""
    pane = str((baseline_pixels.get("samples") or [{}])[0].get("pane") or "XY")
    plane = pane.split()[0].lower()
    baseline = latest_request_for_plane(client.source_requests, plane)
    if baseline is None:
        return {"attempted": True, "error": f"no baseline source request for {plane}"}
    _, baseline_semantic = baseline
    baseline_diagnostics = copy_diagnostics(client)
    response_start = len(client.api_responses)
    client.hold_retry_after_fault = True
    client.command(
        "Fetch.enable",
        {
            "patterns": [
                {
                    "urlPattern": browser.SOURCE_CHUNK_URL_PATTERN,
                    "requestStage": "Request",
                }
            ]
        },
    )
    command = dispatch_slice_step(client)
    fault_seen = pump_until(client, lambda: client.failed_request is not None, 5.0)
    failed_semantic = source_semantics(client.failed_request)
    retry_seen = pump_until(client, lambda: client.held_retry_request is not None, 10.0)
    failure_pixels = capture_pane_pixels(client)
    failure_diagnostics = copy_diagnostics(client)
    retry_pixels = capture_pane_pixels(client)
    retry_released = client.release_held_retry()
    pump_until(
        client,
        lambda: any(
            browser.is_source_chunk_url(str(response.get("url", "")))
            and int(response.get("status", 0)) == 200
            for response in client.api_responses[response_start:]
        ),
        min(timeout_seconds, 20.0),
    )
    ready = wait_until_ready(client, min(timeout_seconds, 20.0))
    settled_pixels = capture_pane_pixels(client)
    settled_diagnostics = copy_diagnostics(client)
    return {
        "attempted": True,
        "command": command,
        "baselinePixels": baseline_pixels,
        "baselineSemantic": baseline_semantic,
        "baselinePresentedSemantic": latest_presented_scene(baseline_diagnostics, plane),
        "failedSemantic": failed_semantic,
        "faultInjected": fault_seen,
        "failurePixels": failure_pixels,
        "failurePresentedSemantic": latest_presented_scene(failure_diagnostics, plane),
        "retryObserved": retry_seen,
        "retryReleased": retry_released,
        "chunkOnlyDelayAvailable": True,
        "retryPixels": retry_pixels,
        "settled": ready,
        "settledPixels": settled_pixels,
        "settledPresentedSemantic": latest_presented_scene(settled_diagnostics, plane),
    }


def delta(after: dict[str, Any], before: dict[str, Any], name: str) -> int:
    return int(after.get(name, 0)) - int(before.get(name, 0))


def visual_probe_delta(before: dict[str, Any], after: dict[str, Any]) -> dict[str, float] | None:
    try:
        left = base64.b64decode(before["probeRgb32"])
        right = base64.b64decode(after["probeRgb32"])
    except (KeyError, TypeError, ValueError):
        return None
    if not left or len(left) != len(right):
        return None
    differences = [abs(a - b) for a, b in zip(left, right)]
    return {
        "meanAbsoluteChannelDelta": sum(differences) / len(differences),
        "changedChannelFraction": sum(value > 8 for value in differences) / len(differences),
    }


def percentile(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    index = max(0, math.ceil(fraction * len(ordered)) - 1)
    return ordered[index]


def warm_interaction(
    client: browser.DevTools, before: dict[str, Any], source_before: int
) -> tuple[dict[str, Any], dict[str, Any]]:
    pane = evaluate(
        client,
        r"""(() => { const pane=document.querySelector('.pane.ortho');
          if(!pane)return null; const r=pane.getBoundingClientRect();
          return {x:r.left+r.width/2,y:r.top+r.height/2}; })()""",
    )
    if not isinstance(pane, dict):
        interaction: dict[str, Any] = {"error": "no orthogonal pane"}
    else:
        # CDP accepts fractional coordinates, but Chromium quantizes synthesized PointerEvent
        # client coordinates. A half-pixel pane centre can therefore make numerically identical
        # press/release commands arrive one CSS pixel apart. Use an integral origin so this is a
        # genuinely returning pan and any source traffic is a renderer defect, not driver drift.
        x, y = int(float(pane["x"])), int(float(pane["y"]))
        evaluate(
            client,
            r"""(() => {
              window.__roztAcceptancePointerEvents=[];
              window.__roztAcceptancePointerListener=event=>{
                if(event.target?.closest?.('.pane.ortho')){
                  window.__roztAcceptancePointerEvents.push({
                    type:event.type,x:event.clientX,y:event.clientY,pointer:event.pointerId
                  });
                }
              };
              for(const type of ['pointerdown','pointerup','pointercancel'])
                document.addEventListener(type,window.__roztAcceptancePointerListener,true);
            })()""",
        )
        client.command(
            "Input.dispatchMouseEvent",
            {"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1},
        )
        # Cross the click-to-pan threshold, return to the exact origin, then exercise repeated
        # one-pixel retained-camera updates. Staying below the threshold would test selection and
        # can legitimately recenter on an inspected feature rather than test panning at all.
        offsets = [5.0, 0.0] + [1.0 if command % 2 == 0 else 0.0 for command in range(58)]
        for offset in offsets:
            client.command(
                "Input.dispatchMouseEvent",
                {
                    "type": "mouseMoved",
                    "x": x + offset,
                    "y": y,
                    "button": "none",
                    "buttons": 1,
                },
            )
        client.command(
            "Input.dispatchMouseEvent",
            {"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1},
        )
        time.sleep(0.5)
        pointer_events = evaluate(
            client,
            r"""(() => {
              const events=window.__roztAcceptancePointerEvents||[];
              const listener=window.__roztAcceptancePointerListener;
              if(listener) for(const type of ['pointerdown','pointerup','pointercancel'])
                document.removeEventListener(type,listener,true);
              delete window.__roztAcceptancePointerEvents;
              delete window.__roztAcceptancePointerListener;
              return events;
            })()""",
        )
        interaction = {
            "commands": 60,
            "gesture": "thresholded-returning-pan",
            "pointerEvents": pointer_events,
        }
    after = copy_diagnostics(client)
    draw_delta = delta(after, before, "draws")
    frames = list(after.get("frames", []))
    warm_frames = frames[-min(draw_delta, len(frames)) :] if draw_delta > 0 else []
    total_cpu = [
        float(frame.get("submitCpuMs", 0.0))
        + float(frame.get("layoutCpuMs", 0.0))
        + float(frame.get("uploadCpuMs", 0.0))
        for frame in warm_frames
    ]
    input_latency = [
        float(frame["inputToPresentMs"])
        for frame in warm_frames
        if frame.get("inputToPresentMs") is not None
    ]
    gaps = [
        float(frame["gapMs"])
        for frame in warm_frames
        if frame.get("gapMs") is not None and float(frame["gapMs"]) > 0
    ]
    measurements = {
        "interaction": interaction,
        "sourceRequestDelta": len(client.source_requests) - source_before,
        "contextDelta": delta(after, before, "contextsCreated"),
        "drawDelta": draw_delta,
        "cameraDelta": delta(after, before, "cameraUpdates"),
        "uploadDelta": delta(after, before, "textureUploads"),
        "uploadByteDelta": delta(after, before, "uploadBytes"),
        "evictionDelta": delta(after, before, "evictions"),
        "resizeDelta": delta(after, before, "resizes"),
        "sceneInstallDelta": delta(after, before, "sceneInstalls"),
        "transportReplyDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "replies"
        ),
        "transportWireByteDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "wireBytes"
        ),
        "browserToWasmCopyByteDelta": delta(
            after.get("transport", {}),
            before.get("transport", {}),
            "browserToWasmCopyBytes",
        ),
        "scalarCopyByteDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "scalarCopyBytes"
        ),
        "planBuildDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "planBuilds"
        ),
        "tileDescriptorAllocationDelta": delta(
            after.get("transport", {}),
            before.get("transport", {}),
            "tileDescriptorAllocations",
        ),
        "warmFrames": warm_frames,
        "cameraCpuP95Ms": percentile(total_cpu, 0.95),
        "inputToPresentP95Ms": percentile(input_latency, 0.95),
        "medianFrameGapMs": statistics.median(gaps) if gaps else None,
    }
    return after, measurements


def display_only_lut_interaction(
    client: browser.DevTools, before: dict[str, Any], source_before: int
) -> dict[str, Any]:
    expression = r"""new Promise(resolve => {
      const input=document.querySelector('.image-channel-control input[aria-label="Contrast white point"]');
      if(!input){resolve({error:'no channel LUT control'});return;}
      const old=Number(input.value), lo=Number(input.min), hi=Number(input.max);
      const next=old < hi ? Math.min(hi,old+1) : Math.max(lo,old-1);
      const setter=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set;
      setter.call(input,String(next));
      input.dispatchEvent(new Event('input',{bubbles:true}));
      setTimeout(()=>resolve({old,next}),500);
    })"""
    interaction = evaluate(client, expression, await_promise=True)
    after = copy_diagnostics(client)
    return {
        "interaction": interaction,
        "sourceRequestDelta": len(client.source_requests) - source_before,
        "uploadDelta": delta(after, before, "textureUploads"),
        "uploadByteDelta": delta(after, before, "uploadBytes"),
        "transportReplyDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "replies"
        ),
        "transportWireByteDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "wireBytes"
        ),
        "browserToWasmCopyByteDelta": delta(
            after.get("transport", {}),
            before.get("transport", {}),
            "browserToWasmCopyBytes",
        ),
        "scalarCopyByteDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "scalarCopyBytes"
        ),
        "planBuildDelta": delta(
            after.get("transport", {}), before.get("transport", {}), "planBuilds"
        ),
        "tileDescriptorAllocationDelta": delta(
            after.get("transport", {}),
            before.get("transport", {}),
            "tileDescriptorAllocations",
        ),
        "displayUpdateDelta": delta(after, before, "displayUpdates"),
        "diagnosticsAfter": after,
    }


def enable_retained_feature_overlays(
    client: browser.DevTools, timeout_seconds: float
) -> dict[str, Any]:
    before = copy_diagnostics(client)
    expression = r"""(() => {
      const result={labels:null,objects:null};
      const block=title=>[...document.querySelectorAll('.layer-block')]
        .find(node=>(node.querySelector(':scope > h3')?.textContent||'').trim().startsWith(title));
      for(const [key,title] of [['labels','Labels'],['objects','Objects & measurements']]){
        const card=block(title)?.querySelector('.feature-card');
        const input=card?.querySelector('.card-title input[type="checkbox"]');
        if(!input){result[key]={error:'missing'};continue;}
        result[key]={name:(card.querySelector('.card-title')?.textContent||'').trim(),wasChecked:input.checked};
        if(!input.checked){
          input.checked=true;
          input.dispatchEvent(new Event('change',{bubbles:true}));
        }
      }
      return result;
    })()"""
    action = evaluate(client, expression)
    deadline = time.monotonic() + timeout_seconds
    after = before
    ready: dict[str, Any] = {}
    while time.monotonic() < deadline:
        ready = wait_until_ready(client, min(1.0, max(0.1, deadline - time.monotonic())))
        after = copy_diagnostics(client)
        frames = list(after.get("frames", []))
        latest = frames[-1] if frames else {}
        if (
            ready.get("ready")
            and int(latest.get("labelPresentationBytes", 0)) > 0
            and int(latest.get("overlayBytes", 0)) > 0
            and delta(after, before, "overlayPrimitives") > 0
        ):
            break
        time.sleep(0.1)
    frames = list(after.get("frames", []))
    latest = frames[-1] if frames else {}
    return {
        "action": action,
        "ready": ready,
        "labelPresentationBytes": int(latest.get("labelPresentationBytes", 0)),
        "overlayBytes": int(latest.get("overlayBytes", 0)),
        "overlaySceneInstallDelta": delta(after, before, "overlaySceneInstalls"),
        "overlayUploadByteDelta": delta(after, before, "overlayUploadBytes"),
        "overlayPrimitiveDelta": delta(after, before, "overlayPrimitives"),
        "pixels": capture_pane_pixels(client),
        "diagnosticsAfter": after,
    }


def enable_retained_track_overlay(
    client: browser.DevTools, timeout_seconds: float
) -> dict[str, Any]:
    before = copy_diagnostics(client)
    action = evaluate(
        client,
        f"""new Promise(resolve => {{
          const deadline=performance.now()+{int(timeout_seconds * 1000)};
          const poll=()=>{{
            const tab=[...document.querySelectorAll('.ribbon-tab')]
              .find(node=>(node.textContent||'').trim()==='Tracking');
            if(tab){{
              tab.click();
              requestAnimationFrame(()=>{{
                const control=[...document.querySelectorAll('label.ribbon-check')]
                  .find(node=>(node.textContent||'').trim()==='Paths');
                const input=control?.querySelector('input[type="checkbox"]');
                if(!input){{resolve({{error:'tracking Paths control missing'}});return;}}
                const wasChecked=input.checked;
                if(!input.checked){{input.checked=true;input.dispatchEvent(new Event('change',{{bubbles:true}}));}}
                resolve({{wasChecked}});
              }});
            }} else if(performance.now()>=deadline) {{resolve({{error:'Tracking ribbon missing'}});}}
            else {{setTimeout(poll,50);}}
          }};
          poll();
        }})""",
        await_promise=True,
    )
    after = before
    ready: dict[str, Any] = {}
    deadline = time.monotonic() + timeout_seconds
    while time.monotonic() < deadline:
        ready = wait_until_ready(client, min(1.0, max(0.1, deadline - time.monotonic())))
        after = copy_diagnostics(client)
        if ready.get("ready") and delta(after, before, "overlaySegments") > 0:
            break
        time.sleep(0.1)
    return {
        "action": action,
        "ready": ready,
        "segmentPrimitiveDelta": delta(after, before, "overlaySegments"),
        "overlayUploadByteDelta": delta(after, before, "overlayUploadBytes"),
        "pixels": capture_pane_pixels(client),
        "diagnosticsAfter": after,
    }


def force_context_recovery(client: browser.DevTools) -> dict[str, Any]:
    expression = r"""new Promise(resolve => {
      const canvas=document.querySelector('.plane-workspace-canvas');
      if(!canvas){resolve({error:'no workspace canvas'});return;}
      const gl=canvas.getContext('webgl2');
      const extension=gl&&gl.getExtension('WEBGL_lose_context');
      if(!extension){resolve({error:'WEBGL_lose_context unavailable'});return;}
      let lost=false,restored=false;
      canvas.addEventListener('webglcontextlost',()=>lost=true,{once:true});
      canvas.addEventListener('webglcontextrestored',()=>restored=true,{once:true});
      extension.loseContext();
      setTimeout(()=>extension.restoreContext(),100);
      const deadline=performance.now()+5000;
      const poll=()=>{
        const statuses=[...document.querySelectorAll('.raw-plane-status')]
          .map(node=>(node.textContent||'').trim());
        if((lost&&restored&&statuses.length===0)||performance.now()>=deadline){
          resolve({lost,restored,statuses,timedOut:!(lost&&restored&&statuses.length===0)});
        } else {setTimeout(poll,25);}
      };
      poll();
    })"""
    value = evaluate(client, expression, await_promise=True)
    if not isinstance(value, dict):
        return {"error": f"context recovery result was {value!r}"}
    # Allow the compositor's restored frame to reach the browser compositor before screenshotting.
    time.sleep(0.25)
    return value


def run_two_tab_lifecycle(
    client: browser.DevTools,
    origin: str,
    first_dataset: str,
    second_dataset: str,
    timeout_seconds: float,
) -> dict[str, Any]:
    def wait_active(index: int) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_seconds
        last: dict[str, Any] = {}
        while time.monotonic() < deadline:
            value = evaluate(
                client,
                r"""(() => {const tabs=[...document.querySelectorAll('.workspace-tabs .tab')]
                  .filter(tab=>tab.querySelector('.tab-close')); const index=tabs.findIndex(tab=>tab.classList.contains('active'));
                  return {index,count:tabs.length,text:index>=0?(tabs[index].querySelector('.tab-name')?.textContent||'').trim():null};})()""",
            )
            if isinstance(value, dict):
                last = value
                if value.get("index") == index:
                    return value
            time.sleep(0.025)
        last["timedOut"] = True
        return last

    source_before_second = len(client.source_requests)
    switch_second = evaluate(
        client,
        f"""new Promise(resolve => {{
          document.querySelector('.workspace-tabs .brand')?.click();
          const deadline=performance.now()+{int(timeout_seconds * 1000)};
          let searched=false;
          const poll=()=>{{
            const input=document.querySelector('.catalog-search');
            if(input&&!searched){{
              searched=true;
              const setter=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set;
              setter.call(input,{json.dumps(second_dataset)});
              input.dispatchEvent(new Event('input',{{bubbles:true}}));
            }}
            const row=[...document.querySelectorAll('.browser-dataset-row')]
              .find(node=>(node.querySelector('.name')?.textContent||'').includes({json.dumps(second_dataset)}));
            if(row){{
              const label=(row.querySelector('.name')?.textContent||'').trim();
              row.querySelector('button.browser-row')?.click();
              resolve({{clicked:label}});
            }} else if(performance.now()>=deadline) {{
              resolve({{error:'catalog dataset row did not appear',searched}});
            }} else {{setTimeout(poll,50);}}
          }};
          setTimeout(poll,0);
        }})""",
        await_promise=True,
    )
    second_active = wait_active(1)
    second_ready = wait_until_ready(client, timeout_seconds)
    time.sleep(2.0 if second_ready.get("ready") else 0.0)
    tab_state = evaluate(
        client,
        r"""(() => [...document.querySelectorAll('.workspace-tabs .tab')]
          .filter(tab=>tab.querySelector('.tab-close'))
          .map((tab,index)=>({index,text:(tab.querySelector('.tab-name')?.textContent||'').trim(),active:tab.classList.contains('active')})))()""",
    )
    second_pixels = capture_pane_pixels(client) if second_ready.get("ready") else {}
    second_source_delta = len(client.source_requests) - source_before_second
    source_before_return = len(client.source_requests)
    switch_back = evaluate(
        client,
        r"""(() => {const tabs=[...document.querySelectorAll('.workspace-tabs .tab')]
          .filter(tab=>tab.querySelector('.tab-close')); if(tabs.length<2)return {error:'fewer than two dataset tabs'};
          tabs[0].click(); return {clicked:(tabs[0].querySelector('.tab-name')?.textContent||'').trim()};})()""",
    )
    return_active = wait_active(0)
    return_ready = wait_until_ready(client, timeout_seconds)
    time.sleep(1.0 if return_ready.get("ready") else 0.0)
    return_pixels = capture_pane_pixels(client) if return_ready.get("ready") else {}
    return_diagnostics = copy_diagnostics(client) if return_ready.get("ready") else {}
    return {
        "tabs": tab_state,
        "firstDataset": first_dataset,
        "secondDataset": second_dataset,
        "switchSecond": switch_second,
        "secondActive": second_active,
        "secondReady": second_ready,
        "secondPixels": second_pixels,
        "secondSourceRequestDelta": second_source_delta,
        "switchBack": switch_back,
        "returnActive": return_active,
        "returnReady": return_ready,
        "returnPixels": return_pixels,
        "returnSourceRequestDelta": len(client.source_requests) - source_before_return,
        "returnDiagnostics": return_diagnostics,
    }


def run_analysis_case(
    executable: str,
    origin: str,
    collection: str,
    dpr: float,
    timeout_seconds: float,
    viewport: tuple[int, int],
    chromium_args: tuple[str, ...],
) -> dict[str, Any]:
    with browser.chromium_case(executable, "none", extra_args=chromium_args) as client:
        client.socket.settimeout(timeout_seconds + 30)
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command(
            "Emulation.setDeviceMetricsOverride",
            {
                "width": viewport[0],
                "height": viewport[1],
                "deviceScaleFactor": dpr,
                "mobile": False,
            },
        )
        client.command(
            "Page.addScriptToEvaluateOnNewDocument",
            {
                "source": KEEP_DEBUG_FLAG + r"""(() => {
                  const clipboard={writeText:async text=>{globalThis.__roztAcceptanceClipboard=text;}};
                  try {Object.defineProperty(navigator,'clipboard',{configurable:true,value:clipboard});}
                  catch(_error){globalThis.__roztClipboardInstallFailed=true;}
                  globalThis.__roztAcceptanceClipboard='';
                })();"""
            },
        )
        url = (
            f"{origin}/?page=analysis&collection="
            f"{urllib.parse.quote(collection)}&debug"
        )
        client.command("Page.navigate", {"url": url})
        deadline = time.monotonic() + timeout_seconds
        selected: dict[str, Any] = {}
        while time.monotonic() < deadline:
            rect = evaluate(
                client,
                r"""(() => {const c=document.querySelector('.embedding-canvas');if(!c)return null;
                const r=c.getBoundingClientRect();return {left:r.left,top:r.top,width:r.width,height:r.height};})()""",
            )
            if isinstance(rect, dict) and rect.get("width", 0) > 0:
                # Hit-test the rendered embedding at deterministic grid positions. The public UI
                # remains the authority: no private store or test-only selection API is used.
                for gy in range(1, 12):
                    for gx in range(1, 12):
                        x = float(rect["left"]) + float(rect["width"]) * gx / 12.0
                        y = float(rect["top"]) + float(rect["height"]) * gy / 12.0
                        for kind, buttons in (("mousePressed", 1), ("mouseReleased", 0)):
                            client.command(
                                "Input.dispatchMouseEvent",
                                {
                                    "type": kind,
                                    "x": x,
                                    "y": y,
                                    "button": "left",
                                    "buttons": buttons,
                                    "clickCount": 1,
                                },
                            )
                        selected = {"x": x, "y": y}
                        time.sleep(0.025)
                        if evaluate(client, "Boolean(document.querySelector('.image-pane-core'))"):
                            break
                    if evaluate(client, "Boolean(document.querySelector('.image-pane-core'))"):
                        break
            if evaluate(client, "Boolean(document.querySelector('.image-pane-core'))"):
                break
            time.sleep(0.1)
        ready = wait_until_ready(client, timeout_seconds)
        if not ready.get("ready"):
            return {
                "collection": collection,
                "dpr": dpr,
                "url": url,
                "selection": selected,
                "ready": ready,
                "problems": [f"analysis source pane did not settle: {ready}"],
            }
        time.sleep(2.0)
        pixels = capture_pane_pixels(client)
        before = copy_diagnostics(client)
        after, warm = warm_interaction(client, before, len(client.source_requests))
        problems: list[str] = []
        geometry = pixels.get("geometry", {})
        if len(geometry.get("canvases", [])) != 1:
            problems.append("analysis source pane does not own exactly one retained workspace canvas")
        samples = pixels.get("samples", [])
        if not samples or not all(sample.get("nonuniform") for sample in samples):
            problems.append("analysis source pane is blank or visually uniform")
        for name in (
            "sourceRequestDelta",
            "uploadDelta",
            "uploadByteDelta",
            "planBuildDelta",
            "tileDescriptorAllocationDelta",
            "resizeDelta",
        ):
            if warm.get(name) != 0:
                problems.append(f"analysis warm interaction {name} is {warm.get(name)}, expected zero")
        return {
            "collection": collection,
            "dpr": dpr,
            "url": url,
            "selection": selected,
            "ready": ready,
            "pixels": pixels,
            "diagnosticsBeforeWarm": before,
            "diagnosticsAfterWarm": after,
            "warm": warm,
            "sourceRequests": client.source_requests,
            "consoleErrors": client.console_errors,
            "problems": problems,
        }


def gpu_identity(diagnostics: dict[str, Any]) -> dict[str, Any]:
    contexts = diagnostics.get("contexts", [])
    context = contexts[-1] if contexts else {}
    renderer = str(context.get("unmaskedRenderer") or "")
    vendor = str(context.get("unmaskedVendor") or "")
    combined = f"{vendor} {renderer}".lower()
    software = any(marker in combined for marker in SOFTWARE_RENDERER_MARKERS)
    identified = bool(renderer.strip())
    return {
        "vendor": context.get("vendor"),
        "renderer": context.get("renderer"),
        "unmaskedVendor": context.get("unmaskedVendor"),
        "unmaskedRenderer": context.get("unmaskedRenderer"),
        "maxViewportDims": context.get("maxViewportDims"),
        "identified": identified,
        "software": software,
        "timingEligible": identified and not software,
    }


def validate_case(case: dict[str, Any], require_hardware: bool) -> list[str]:
    problems: list[str] = []
    ready = case.get("ready", {})
    if not ready.get("ready"):
        problems.append(f"raw planes did not settle: {ready}")
        return problems
    startup = case.get("startup", {})
    first_useful_pixels = case.get("firstUsefulPixels", {})
    if not pane_pixels_are_visible(first_useful_pixels):
        problems.append("first presented frame was not a scientifically useful visible image")
    first_useful_ms = float(startup.get("firstUsefulImageMs", math.inf))
    if first_useful_ms > 15_000.0:
        problems.append(
            f"first scientifically useful image took {first_useful_ms:.0f} ms, required <=15000 ms"
        )
    if startup.get("settledDiagnostics", {}).get("timedOutWaitingForQuiescence"):
        problems.append("startup refinement did not reach an observed quiescent state")
    initial_pixels = case.get("initialPixels", {})
    initial_diagnostics = case.get("diagnosticsBeforeWarm", {})
    if int(initial_diagnostics.get("unexplainedResourceReuploads", 0)) != 0:
        problems.append(
            "immutable GPU resources were reuploaded without an intervening eviction or "
            f"context reconstruction: {initial_diagnostics.get('unexplainedResourceReuploads')}"
        )
    if int(initial_diagnostics.get("overlayFullPaneClears", 0)) != 0:
        problems.append("retained overlays performed a legacy full-pane backing-buffer clear")
    geometry = initial_pixels.get("geometry", {})
    if len(geometry.get("canvases", [])) != 1:
        problems.append("workspace does not have exactly one shared 2D canvas")
    samples = initial_pixels.get("samples", [])
    if not samples:
        problems.append("no visible 2D pane anchors were sampled")
    for sample in samples:
        pane = sample.get("pane") or sample.get("index")
        if not sample.get("scientificNonuniform"):
            problems.append(f"2D pane {pane} has no nonuniform scientific compositor pixels")
        mismatch = float(sample.get("visibleScientificMismatchFraction", 1.0))
        mean_delta = float(sample.get("visibleScientificMeanAbsDelta", 255.0))
        if mismatch > 0.5 and mean_delta > 12.0:
            problems.append(
                f"2D pane {pane} compositor is visually occluded "
                f"({mismatch:.1%} mismatched pixels, mean delta {mean_delta:.1f})"
            )
    viewport = geometry.get("viewport", [0, 0, 0])
    dpr = float(viewport[2]) if len(viewport) >= 3 else 0.0
    requested_dpr = float(case.get("dpr", 0.0))
    if abs(dpr - requested_dpr) > 0.05:
        problems.append(f"devicePixelRatio {dpr} does not match requested {requested_dpr}")
    for canvas in geometry.get("canvases", []):
        expected = [round(float(canvas["width"]) * dpr), round(float(canvas["height"]) * dpr)]
        backing = list(canvas.get("backing", []))
        if len(backing) != 2 or any(abs(int(a) - int(b)) > 1 for a, b in zip(backing, expected)):
            problems.append(f"canvas backing {backing} does not match DPR extent {expected}")

    browser_volume = case.get("browserWebgpu3d")
    if browser_volume is not None:
        action = browser_volume.get("action", {})
        state = browser_volume.get("state", {})
        if action.get("error") or not action.get("clicked"):
            problems.append(f"public WebGPU renderer control failed: {action}")
        if not action.get("webgpuApi"):
            problems.append("browser WebGPU case exposed no navigator.gpu API")
        if not action.get("adapterGranted"):
            problems.append(f"browser WebGPU adapter was not granted: {action}")
        if not action.get("activeAfterClick") or action.get("backendAfterClick") != "BrowserWebGpuVolume":
            problems.append(f"public WebGPU selection did not atomically activate its surface: {action}")
        if not state.get("ready") or state.get("backend") != "BrowserWebGpuVolume":
            problems.append(f"browser WebGPU volume surface did not settle: {state}")
        if state.get("browserRenderStatus") != "Presented":
            problems.append(
                "browser WebGPU request did not reach the typed Presented state: "
                f"{state.get('browserRenderStatus')!r}"
            )
        if int(state.get("shared2dCanvases", 0)) != 1:
            problems.append("browser WebGPU workspace lost its single shared 2D compositor")
        if int(state.get("visible2dAnchors", 0)) < 1:
            problems.append("browser WebGPU workspace exposed no compatible 2D pane")
        if not browser_volume.get("pixels", {}).get("nonuniform"):
            problems.append("browser WebGPU volume surface is visually uniform")
        try:
            layout = [int(value) for value in str(state.get("layoutRect", "")).split(",")]
            pane = state["paneRect"]
            workspace = state["workspaceRect"]
            scale = float(state["dpr"])
            expected = [
                round((float(pane["left"]) - float(workspace["left"])) * scale),
                round((float(pane["top"]) - float(workspace["top"])) * scale),
                round(float(pane["width"]) * scale),
                round(float(pane["height"]) * scale),
            ]
            if len(layout) != 4 or any(abs(left - right) > 2 for left, right in zip(layout, expected)):
                problems.append(
                    f"browser WebGPU atomic layout rect {layout} differs from DOM/DPR rect {expected}"
                )
        except (KeyError, TypeError, ValueError):
            problems.append(f"browser WebGPU surface has invalid atomic layout evidence: {state}")

    warm = case.get("warm", {})
    for name in (
        "sourceRequestDelta",
        "contextDelta",
        "uploadDelta",
        "uploadByteDelta",
        "evictionDelta",
        "resizeDelta",
        "sceneInstallDelta",
        "transportReplyDelta",
        "transportWireByteDelta",
        "browserToWasmCopyByteDelta",
        "scalarCopyByteDelta",
        "planBuildDelta",
        "tileDescriptorAllocationDelta",
    ):
        if warm.get(name) != 0:
            problems.append(f"warm interaction {name} is {warm.get(name)}, expected zero")
    if int(warm.get("cameraDelta", 0)) < 1 or int(warm.get("drawDelta", 0)) < 1:
        problems.append("warm interaction did not update and present a camera")

    lut = case.get("displayOnlyLut", {})
    if lut.get("interaction", {}).get("error"):
        problems.append(f"display-only LUT driver failed: {lut['interaction']['error']}")
    for name in (
        "sourceRequestDelta",
        "uploadDelta",
        "uploadByteDelta",
        "transportReplyDelta",
        "transportWireByteDelta",
        "browserToWasmCopyByteDelta",
        "scalarCopyByteDelta",
        "planBuildDelta",
        "tileDescriptorAllocationDelta",
    ):
        if lut.get(name) != 0:
            problems.append(f"display-only LUT {name} is {lut.get(name)}, expected zero")
    if int(lut.get("displayUpdateDelta", 0)) < 1:
        problems.append("display-only LUT edit did not update retained presentation state")

    overlays = case.get("retainedFeatureOverlays")
    if overlays is not None:
        action = overlays.get("action", {})
        if action.get("labels", {}).get("error") or action.get("objects", {}).get("error"):
            problems.append(f"retained overlay controls were unavailable: {action}")
        if int(overlays.get("labelPresentationBytes", 0)) <= 0:
            problems.append("visible label fixture retained no label-presentation GPU resource")
        if int(overlays.get("overlayBytes", 0)) <= 0:
            problems.append("visible object fixture retained no overlay GPU buffer")
        if int(overlays.get("overlayPrimitiveDelta", 0)) <= 0:
            problems.append("visible object fixture drew no retained overlay primitives")
        for sample in overlays.get("pixels", {}).get("samples", []):
            if not sample.get("nonuniform"):
                problems.append(
                    f"feature-heavy pane {sample.get('index')} became visually uniform"
                )

    tracks = case.get("retainedTrackOverlay")
    if tracks is not None:
        if tracks.get("action", {}).get("error"):
            problems.append(f"retained track control was unavailable: {tracks['action']}" )
        if int(tracks.get("segmentPrimitiveDelta", 0)) <= 0:
            problems.append("visible track fixture drew no retained segment primitives")
        if int(tracks.get("overlayUploadByteDelta", 0)) <= 0:
            problems.append("visible track fixture uploaded no retained overlay buffer")
        for sample in tracks.get("pixels", {}).get("samples", []):
            if not sample.get("nonuniform"):
                problems.append(f"track-heavy pane {sample.get('index')} became visually uniform")

    tabs = case.get("twoTabLifecycle")
    if tabs is not None:
        if len(tabs.get("tabs", [])) != 2:
            problems.append(f"two-tab fixture exposed the wrong tab set: {tabs.get('tabs')}")
        for phase in ("secondReady", "returnReady"):
            if not tabs.get(phase, {}).get("ready"):
                problems.append(f"two-tab lifecycle {phase} did not settle: {tabs.get(phase)}")
        for phase in ("secondPixels", "returnPixels"):
            phase_samples = tabs.get(phase, {}).get("samples", [])
            if not phase_samples or not all(sample.get("nonuniform") for sample in phase_samples):
                problems.append(f"two-tab lifecycle {phase} exposed a blank 2D pane")
        if int(tabs.get("returnSourceRequestDelta", -1)) != 0:
            problems.append(
                "returning to a warm retained tab issued "
                f"{tabs.get('returnSourceRequestDelta')} source requests"
            )

    recovery = case.get("contextRecovery", {})
    if not recovery.get("lost") or not recovery.get("restored") or recovery.get("timedOut"):
        problems.append(f"WebGL context did not recover automatically: {recovery}")
    recovered_samples = case.get("recoveredPixels", {}).get("samples", [])
    if len(recovered_samples) != len(samples):
        problems.append(
            f"context recovery exposed {len(recovered_samples)} panes, expected {len(samples)}"
        )
    for sample in recovered_samples:
        pane = sample.get("pane") or sample.get("index")
        if not sample.get("scientificNonuniform"):
            problems.append(f"recovered 2D pane {pane} has no scientific compositor pixels")
        mismatch = float(sample.get("visibleScientificMismatchFraction", 1.0))
        mean_delta = float(sample.get("visibleScientificMeanAbsDelta", 255.0))
        if mismatch > 0.5 and mean_delta > 12.0:
            problems.append(f"recovered 2D pane {pane} compositor is visually occluded")
    final_diagnostics = case.get("diagnosticsAfterRecovery", {})
    if int(final_diagnostics.get("unexplainedResourceReuploads", 0)) != 0:
        problems.append(
            "immutable GPU resources were reuploaded without an intervening eviction inside "
            "one context residency"
        )
    if int(final_diagnostics.get("resourceReuploads", 0)) != int(
        final_diagnostics.get("explainedResourceReuploads", 0)
    ):
        problems.append("GPU resource reupload accounting is not balanced")
    if int(final_diagnostics.get("overlayFullPaneClears", 0)) != 0:
        problems.append("retained overlays performed a full-pane backing-buffer clear")

    pyramid = case.get("pyramidTransition")
    if pyramid is not None:
        if not pyramid.get("crossedLevel"):
            problems.append(
                "pyramid driver did not observe a source request at a different level: "
                f"{pyramid.get('error') or pyramid.get('baselineSemantic')}"
            )
        for sample in pyramid.get("inFlightPixels", {}).get("samples", []):
            if not sample.get("nonuniform"):
                problems.append(
                    f"pyramid transition blanked pane {sample.get('index')} while refinement was in flight"
                )
        if not pyramid.get("settled", {}).get("ready"):
            problems.append(f"pyramid transition did not settle: {pyramid.get('settled')}")
        baseline_semantic = pyramid.get("baselineSemantic")
        requested_semantic = pyramid.get("requestedSemantic")
        baseline_presented = pyramid.get("baselinePresentedSemantic")
        in_flight_presented = pyramid.get("inFlightPresentedSemantic")
        settled_presented = pyramid.get("settledPresentedSemantic")
        if not semantic_matches_request(baseline_presented, baseline_semantic):
            problems.append(
                f"baseline presented semantic does not match its source request: {baseline_presented}"
            )
        if requested_semantic and not (
            semantic_matches_request(in_flight_presented, baseline_semantic)
            or semantic_matches_request(in_flight_presented, requested_semantic)
        ):
            problems.append(
                "pyramid replacement presented a semantic key that was neither the admitted "
                f"front nor the requested replacement: {in_flight_presented}"
            )
        if requested_semantic and not semantic_matches_request(
            settled_presented, requested_semantic
        ):
            problems.append(
                f"settled pyramid scene does not match requested replacement: {settled_presented}"
            )
        reverse_samples = pyramid.get("reversePixels", {}).get("samples", [])
        if not reverse_samples or not all(sample.get("nonuniform") for sample in reverse_samples):
            problems.append("reverse pyramid replacement exposed a blank pane")
        if not semantic_matches_request(
            pyramid.get("reversePresentedSemantic"), baseline_semantic
        ):
            problems.append(
                "reverse/cached pyramid replacement did not restore the baseline semantic level"
            )

    fault = case.get("faultedSliceRefinement")
    if fault is not None:
        if not fault.get("faultInjected") or not fault.get("retryObserved"):
            problems.append(
                "warm source fault was not injected and retried: "
                f"fault={fault.get('faultInjected')} retry={fault.get('retryObserved')}"
            )
        failure_samples = fault.get("failurePixels", {}).get("samples", [])
        retry_samples = fault.get("retryPixels", {}).get("samples", [])
        if not failure_samples or not all(sample.get("nonuniform") for sample in failure_samples):
            problems.append("transient/slow source refinement exposed a blank pane")
        baseline_samples = fault.get("baselinePixels", {}).get("samples", [])
        if baseline_samples and failure_samples:
            baseline_xy = baseline_samples[0]
            failure_xy = failure_samples[0]
            visual_delta = visual_probe_delta(baseline_xy, failure_xy)
            fault["failureFrontVisualDelta"] = visual_delta
            if (
                visual_delta is None
                or visual_delta["meanAbsoluteChannelDelta"] > 2.0
                or visual_delta["changedChannelFraction"] > 0.05
            ):
                problems.append(
                    "the previously admitted XY front was not visually stable after the source fault: "
                    f"{visual_delta}"
                )
        failed = fault.get("failedSemantic") or {}
        baseline_semantic = fault.get("baselineSemantic") or {}
        if failed.get("cut") == baseline_semantic.get("cut"):
            problems.append("fault driver did not request a different XY cut")
        if not fault.get("settled", {}).get("ready"):
            problems.append(f"faulted slice refinement did not settle: {fault.get('settled')}")
        if not semantic_matches_request(
            fault.get("baselinePresentedSemantic"), baseline_semantic
        ):
            problems.append("fault test baseline did not expose the admitted semantic front")
        if not semantic_matches_request(
            fault.get("failurePresentedSemantic"), baseline_semantic
        ):
            problems.append(
                "failed replacement displaced or relabelled the previously admitted semantic front"
            )
        failed_semantic = fault.get("failedSemantic")
        if failed_semantic and not semantic_matches_request(
            fault.get("settledPresentedSemantic"), failed_semantic
        ):
            problems.append("retried slice settled with the wrong semantic front")

    identity = case.get("gpu", {})
    if require_hardware and not identity.get("timingEligible"):
        problems.append(f"hardware GPU identity is required for timing: {identity}")
    if identity.get("timingEligible"):
        cpu_p95 = warm.get("cameraCpuP95Ms")
        if cpu_p95 is None or float(cpu_p95) >= 2.0:
            problems.append(f"warm camera CPU p95 is {cpu_p95} ms, required <2 ms")
        latency_p95 = warm.get("inputToPresentP95Ms")
        interval = warm.get("medianFrameGapMs")
        if latency_p95 is None or interval is None or float(latency_p95) >= 2.0 * float(interval):
            problems.append(
                f"input-to-present p95 {latency_p95} ms exceeds two measured intervals ({interval} ms)"
            )
    gpu_high_water = max(
        (
            max(
                int(snapshot.get("gpuBytesHighWater", 0)),
                int(frame.get("gpuBytes", frame.get("textureBytes", 0))),
            )
            for snapshot in (
                case.get("diagnosticsBeforeWarm", {}),
                case.get("diagnosticsAfterWarm", {}),
                case.get("displayOnlyLut", {}).get("diagnosticsAfter", {}),
                (case.get("retainedFeatureOverlays") or {}).get("diagnosticsAfter", {}),
                (case.get("twoTabLifecycle") or {}).get("returnDiagnostics", {}),
                case.get("diagnosticsAfterRecovery", {}),
            )
            for frame in snapshot.get("frames", [])
        ),
        default=0,
    )
    if gpu_high_water > 128 * 1024 * 1024:
        problems.append(f"aggregate GPU high-water is {gpu_high_water} bytes, over 128 MiB")
    case["gpuHighWaterBytes"] = gpu_high_water
    cpu_cache_high_water = max(
        (
            int(snapshot.get("cpuCache", {}).get("totalBytes", 0))
            for snapshot in (
                case.get("diagnosticsBeforeWarm", {}),
                case.get("diagnosticsAfterWarm", {}),
                case.get("displayOnlyLut", {}).get("diagnosticsAfter", {}),
                (case.get("retainedFeatureOverlays") or {}).get("diagnosticsAfter", {}),
                (case.get("twoTabLifecycle") or {}).get("returnDiagnostics", {}),
                case.get("diagnosticsAfterRecovery", {}),
            )
        ),
        default=0,
    )
    if cpu_cache_high_water > 512 * 1024 * 1024:
        problems.append(
            f"shared decoded CPU cache is {cpu_cache_high_water} bytes, over 512 MiB"
        )
    case["cpuCacheHighWaterBytes"] = cpu_cache_high_water
    return problems


def repository_revision(root: pathlib.Path) -> dict[str, Any]:
    def git(*arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ("git", *arguments), cwd=root, text=True, capture_output=True, check=False
        )

    revision = git("rev-parse", "HEAD")
    dirty = git("diff", "--quiet")
    untracked = git("ls-files", "--others", "--exclude-standard")
    return {
        "commit": revision.stdout.strip() if revision.returncode == 0 else None,
        "dirty": dirty.returncode != 0 or bool(untracked.stdout.strip()),
    }


def run_case(
    executable: str,
    origin: str,
    spec: CaseSpec,
    dpr: float,
    timeout_seconds: float,
    viewport: tuple[int, int],
    latency_ms: float,
    pyramid_transition: bool,
    faulted_refinement: bool,
    track_overlay: bool,
    chromium_args: tuple[str, ...],
    disable_decode_worker: bool,
) -> dict[str, Any]:
    fault_mode = "http-503" if faulted_refinement else "none"
    with browser.chromium_case(
        executable, fault_mode, extra_args=chromium_args
    ) as client:
        client.socket.settimeout(timeout_seconds + 30)
        browser_version = client.command("Browser.getVersion")
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command(
            "Emulation.setDeviceMetricsOverride",
            {
                "width": viewport[0],
                "height": viewport[1],
                "deviceScaleFactor": dpr,
                "mobile": False,
            },
        )
        client.command(
            "Page.addScriptToEvaluateOnNewDocument",
            {
                "source": (
                    f"globalThis.__ROZT_DISABLE_DECODE_WORKER={str(disable_decode_worker).lower()};"
                    + KEEP_DEBUG_FLAG
                    + r"""(() => {
                  const clipboard={writeText:async text=>{globalThis.__roztAcceptanceClipboard=text;}};
                  try {Object.defineProperty(navigator,'clipboard',{configurable:true,value:clipboard});}
                  catch(_error){globalThis.__roztClipboardInstallFailed=true;}
                  globalThis.__roztAcceptanceClipboard='';
                })();"""
                )
            },
        )
        url = spec.navigation_url(origin)
        startup_started = time.monotonic()
        client.command("Page.navigate", {"url": url})
        ready = wait_until_ready(client, timeout_seconds)
        shared_restore = None
        if spec.shared_view is not None:
            expected = evaluate(client, f"fetch('/v1/shared-views/{spec.shared_view}').then(r=>r.json()).then(v=>v.snapshot.imageInstances.filter(i=>i.visible).length)", await_promise=True)
            deadline = time.monotonic() + timeout_seconds
            while time.monotonic() < deadline:
                shared_restore = evaluate(client, r"""(() => ({
                    sourceCards: document.querySelectorAll('.image-layer-card .card-title').length,
                    pending: /Validating comparison sources|Loading annotations|waiting for the volume frame|server volume preview|refining via/i.test(document.body.innerText)
                }))()""")
                if shared_restore.get('sourceCards') == expected and not shared_restore.get('pending'):
                    break
                time.sleep(0.1)
            if shared_restore.get('sourceCards') != expected or shared_restore.get('pending'):
                ready['ready'] = False
                ready['sharedRestore'] = shared_restore
        dom_ready_ms = (time.monotonic() - startup_started) * 1000.0
        if not ready.get("ready"):
            return {
                "name": spec.name,
                "dataset": spec.dataset,
                "dpr": dpr,
                "url": url,
                "ready": ready,
                "sourceRequests": client.source_requests,
                "apiRequests": client.api_requests,
                "apiResponses": client.api_responses,
                "consoleErrors": client.console_errors,
                "browserVersion": browser_version,
            }
        required_panes = int(ready.get("anchorCount", 0))
        first_presented = wait_for_presented_planes(
            client, required_panes, timeout_seconds
        )
        # Renderer counters precede browser composition. The startup contract is the first
        # scientifically useful image a user can actually see, not the first submitted draw.
        first_useful_pixels = wait_for_visible_scientific_pixels(
            client, min(timeout_seconds, 15.0)
        )
        first_useful_ms = (time.monotonic() - startup_started) * 1000.0
        # Do not contaminate the warm-camera and LUT phases with startup refinement. Stability is
        # observed from source, decode, scene and upload counters instead of an arbitrary sleep.
        settled = wait_for_renderer_quiescence(
            client, required_panes, min(timeout_seconds, 30.0)
        )
        settled_ms = (time.monotonic() - startup_started) * 1000.0
        browser_webgpu = (
            enable_browser_webgpu_volume(client, timeout_seconds)
            if spec.browser_webgpu
            else None
        )
        if browser_webgpu is not None:
            # Switching the 3D renderer re-lays out the workspace; the 2D panes settle on it
            # (a re-plan without source traffic) before the warm-camera baseline is taken.
            settled = wait_for_renderer_quiescence(
                client, required_panes, min(timeout_seconds, 30.0)
            )
        initial_pixels = capture_pane_pixels(client)
        before = settled
        source_before = len(client.source_requests)
        if latency_ms > 0:
            client.command(
                "Network.emulateNetworkConditions",
                {
                    "offline": False,
                    "latency": latency_ms,
                    "downloadThroughput": -1,
                    "uploadThroughput": -1,
                    "connectionType": "wifi",
                },
            )
        after, warm = warm_interaction(client, before, source_before)
        display_only_lut = display_only_lut_interaction(
            client, after, len(client.source_requests)
        )
        # The latency case is specifically a warm-cache interaction gate. Do not make later
        # acquisition fixtures artificially serialize hundreds of independent chunk responses;
        # those phases test semantic replacement rather than remote startup throughput.
        if latency_ms > 0:
            client.command(
                "Network.emulateNetworkConditions",
                {
                    "offline": False,
                    "latency": 0,
                    "downloadThroughput": -1,
                    "uploadThroughput": -1,
                    "connectionType": "wifi",
                },
            )
        pyramid = (
            run_pyramid_transition(client, timeout_seconds, capture_pane_pixels(client))
            if pyramid_transition
            else None
        )
        fault = (
            run_faulted_slice_refinement(client, timeout_seconds, capture_pane_pixels(client))
            if faulted_refinement
            else None
        )
        retained_feature_overlays = (
            enable_retained_feature_overlays(client, timeout_seconds)
            if faulted_refinement
            else None
        )
        retained_track_overlay = (
            enable_retained_track_overlay(client, timeout_seconds) if track_overlay else None
        )
        recovery = force_context_recovery(client)
        recovered_pixels = wait_for_visible_scientific_pixels(client, 10.0)
        recovered_diagnostics = copy_diagnostics(client)
        two_tab_lifecycle = (
            run_two_tab_lifecycle(
                client, origin, spec.dataset, DEFAULT_PYRAMID_DATASET, timeout_seconds
            )
            if faulted_refinement
            else None
        )
        return {
            "name": spec.name,
            "dataset": spec.dataset,
            "dpr": dpr,
            "url": url,
            "ready": ready,
            "sharedRestore": shared_restore,
            "startup": {
                "domReadyMs": dom_ready_ms,
                "firstUsefulImageMs": first_useful_ms,
                "settledMs": settled_ms,
                "firstPresentedDiagnostics": first_presented,
                "settledDiagnostics": settled,
            },
            "firstUsefulPixels": first_useful_pixels,
            "initialPixels": initial_pixels,
            "diagnosticsBeforeWarm": before,
            "diagnosticsAfterWarm": after,
            "warm": warm,
            "displayOnlyLut": display_only_lut,
            "browserWebgpu3d": browser_webgpu,
            "pyramidTransition": pyramid,
            "faultedSliceRefinement": fault,
            "retainedFeatureOverlays": retained_feature_overlays,
            "retainedTrackOverlay": retained_track_overlay,
            "gpu": gpu_identity(after),
            "contextRecovery": recovery,
            "recoveredPixels": recovered_pixels,
            "diagnosticsAfterRecovery": recovered_diagnostics,
            "twoTabLifecycle": two_tab_lifecycle,
            "sourceRequests": client.source_requests,
            "apiRequests": client.api_requests,
            "apiResponses": client.api_responses,
            "consoleErrors": client.console_errors,
            "latencyMs": latency_ms,
            "decodeWorkerDisabled": disable_decode_worker,
            "browserVersion": browser_version,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", default="http://127.0.0.1:9876")
    parser.add_argument("--case", action="append", type=parse_case, dest="cases")
    parser.add_argument("--shared-view", action="append", type=parse_shared_view, dest="shared_views", help="test a saved multi-image view as NAME=sv_ID")
    parser.add_argument("--dpr", action="append", type=float, dest="dprs")
    parser.add_argument("--chromium")
    parser.add_argument(
        "--chromium-arg",
        action="append",
        default=[],
        help="extra Chromium argument; repeat as needed (use --chromium-arg=--flag)",
    )
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--viewport", default="1200x900")
    parser.add_argument("--latency-ms", type=float, default=0.0)
    parser.add_argument(
        "--pyramid-dataset",
        action="append",
        dest="pyramid_datasets",
        help=(
            "dataset whose first orthogonal pane must cross an observed pyramid level "
            "boundary (default: 2079_R1); repeat to mark more datasets"
        ),
    )
    parser.add_argument(
        "--track-dataset",
        action="append",
        dest="track_datasets",
        help=(
            "dataset whose visible trajectory paths must use retained segment buffers "
            "(default: the Aftab A-1-0 tracking fixture); repeat to mark more datasets"
        ),
    )
    parser.add_argument(
        "--fault-dataset",
        action="append",
        dest="fault_datasets",
        help=(
            "3D dataset whose warm XY cut must retain its front across one 503 and retry "
            "(default: bjorn-2466-center); repeat to mark more datasets"
        ),
    )
    parser.add_argument(
        "--analysis-collection",
        action="append",
        dest="analysis_collections",
        help=(
            "analysis collection whose clicked source-image pane must use the retained renderer; "
            "the default matrix uses nedal-all-features-pca"
        ),
    )
    parser.add_argument("--require-hardware", action="store_true")
    parser.add_argument(
        "--disable-decode-worker",
        action="store_true",
        help="force the synchronous RZC1 path for worker-on/off equivalence runs",
    )
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    try:
        width_text, height_text = arguments.viewport.lower().split("x", 1)
        viewport = (int(width_text), int(height_text))
        if min(viewport) <= 0:
            raise ValueError
    except ValueError as error:
        raise SystemExit("--viewport must be positive WIDTHxHEIGHT") from error
    if arguments.latency_ms < 0:
        raise SystemExit("--latency-ms must be nonnegative")

    root = pathlib.Path(__file__).resolve().parents[1]
    executable = browser.chromium_executable(arguments.chromium)
    origin = arguments.origin.rstrip("/")
    cases = (arguments.cases or []) + (arguments.shared_views or [])
    if not cases:
        cases = [parse_case(value) for value in DEFAULT_CASES]
    if arguments.cases is None and not arguments.shared_views and arguments.require_hardware:
        cases.append(parse_case("browser-webgpu-3d=bjorn-2466-center"))
    dprs = arguments.dprs or [1.0, 2.0]
    pyramid_datasets = set(arguments.pyramid_datasets or [DEFAULT_PYRAMID_DATASET])
    fault_datasets = set(arguments.fault_datasets or [DEFAULT_FAULT_DATASET])
    track_datasets = set(arguments.track_datasets or [DEFAULT_TRACK_DATASET])
    analysis_collections = arguments.analysis_collections or (
        [] if arguments.cases or arguments.shared_views else [DEFAULT_ANALYSIS_COLLECTION]
    )
    document: dict[str, Any] = {
        "schema": "rozt.retained-2d-acceptance.v1",
        "createdUnixSeconds": time.time(),
        "revision": repository_revision(root),
        "origin": origin,
        "chromium": executable,
        "viewport": list(viewport),
        "requireHardware": arguments.require_hardware,
        "cases": [],
        "analysisCases": [],
    }
    failed = False
    for spec in cases:
        for dpr in dprs:
            case = run_case(
                executable,
                origin,
                spec,
                dpr,
                arguments.timeout,
                viewport,
                arguments.latency_ms,
                spec.dataset in pyramid_datasets,
                spec.dataset in fault_datasets and not spec.browser_webgpu,
                spec.dataset in track_datasets,
                tuple(arguments.chromium_arg),
                arguments.disable_decode_worker,
            )
            case["problems"] = validate_case(case, arguments.require_hardware)
            failed |= bool(case["problems"])
            document["cases"].append(case)
            print(
                f"{spec.name} DPR {dpr:g}: "
                f"{'FAIL' if case['problems'] else 'PASS'}"
                + (f" — {'; '.join(case['problems'])}" if case["problems"] else ""),
                flush=True,
            )
    for collection in analysis_collections:
        for dpr in dprs:
            case = run_analysis_case(
                executable,
                origin,
                collection,
                dpr,
                arguments.timeout,
                viewport,
                tuple(arguments.chromium_arg),
            )
            failed |= bool(case["problems"])
            document["analysisCases"].append(case)
            print(
                f"analysis:{collection} DPR {dpr:g}: "
                f"{'FAIL' if case['problems'] else 'PASS'}"
                + (f" — {'; '.join(case['problems'])}" if case["problems"] else ""),
                flush=True,
            )
    report = pathlib.Path(arguments.report)
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")
    print(f"wrote {report}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
