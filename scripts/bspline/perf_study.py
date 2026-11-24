#!/usr/bin/env python3
"""Interaction cost versus image-instance count (2D pan/zoom/crosshair, 3D orbit).

Builds views with N instances from a base shared view (taking its instances in order and
duplicating them, with new instance ids, beyond the base count), publishes them on a test server
(dataset ids are mapped by logical path, optionally to a variant folder without B-spline sidecars)
and measures each:
- 2D: scripts/bspline/pane_interaction_profile.py (renderer frame gaps, browser frame intervals,
  main-thread busy, script time);
- 3D: orbit steps in the volume pane; per step the time from input to the final server frame and
  the server's own breakdown parsed from the status line (render, GPU, delivery, decode).

usage: perf_study.py --origin http://127.0.0.1:9877 --base-view view.json --base-origin URL
       --folder disk14_17_v2 [--nofield-folder disk14_17_nofield] --counts 1 3 5 9 16 32 --out DIR
"""

from __future__ import annotations

import argparse
import copy
import json
import pathlib
import re
import statistics
import subprocess
import sys
import time
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
from bspline_browser_acceptance import HARDWARE_ARGS  # noqa: E402


def get(url):
    with urllib.request.urlopen(url) as response:
        return json.load(response)


def build_view(base: dict, base_origin: str, origin: str, folder: str, count: int) -> str:
    """Publish a view with `count` instances on `origin`; return its token."""
    records = get(f"{origin}/v1/datasets")["records"]
    by_path = {tuple(r["logicalPath"][-2:]): r for r in records}
    snapshot = copy.deepcopy(base["snapshot"])
    images = snapshot["imageInstances"]
    names = {}
    for image in images:
        path = get(f"{base_origin}/v1/datasets/{image['datasetId']}/catalog-record")["records"][0]["logicalPath"]
        names[image["datasetId"]] = path[-1]
    channels = snapshot["scene"].get("channels", [])
    layers = snapshot["scene"].get("layers", [])
    chosen, chosen_channels, chosen_layers = [], [], []
    for k in range(count):
        source = images[k % len(images)]
        image = copy.deepcopy(source)
        suffix = "" if k < len(images) else f"-d{k // len(images)}"
        image["instanceId"] = source["instanceId"] + suffix
        record = by_path[(folder, names[source["datasetId"]])]
        old_id = source["datasetId"]
        image["datasetId"] = record["id"]
        image["sourceRevision"] = f"dataset-v{record['publicationVersion']};{record['fingerprint']}"
        chosen.append(image)
        key = f"image:{source['instanceId']}"
        for channel in channels:
            if channel["layerKey"] == key:
                channel = copy.deepcopy(channel)
                channel["layerKey"] = f"image:{image['instanceId']}"
                channel["datasetId"] = record["id"]
                chosen_channels.append(channel)
        for layer in layers:
            if layer.get("stableKey") == key:
                layer = copy.deepcopy(layer)
                layer["stableKey"] = f"image:{image['instanceId']}"
                chosen_layers.append(layer)
        del old_id
    snapshot["imageInstances"] = chosen
    snapshot["scene"]["channels"] = chosen_channels
    snapshot["scene"]["layers"] = chosen_layers
    snapshot.pop("instanceOverlays", None)
    primary = chosen[0]["datasetId"]
    request = urllib.request.Request(f"{origin}/v1/datasets/{primary}/shared-views",
                                     data=json.dumps({"snapshot": snapshot}).encode(),
                                     headers={"content-type": "application/json"}, method="POST")
    with urllib.request.urlopen(request) as response:
        return json.load(response)["token"]


STATUS_JS = "document.querySelector('.status-bar, footer')?.textContent || ''"


def parse_status(text: str) -> dict:
    out = {}
    for key, pattern in (("totalMs", r"\bin (\d+(?:\.\d+)?) ms"), ("gpuMs", r"GPU (\d+(?:\.\d+)?) ms"),
                         ("prepareMs", r"prepare (\d+(?:\.\d+)?) ms"), ("encodeMs", r"encode (\d+(?:\.\d+)?) ms"),
                         ("visibleMs", r"visible (\d+(?:\.\d+)?) ms"), ("deliveryMs", r"delivery (\d+(?:\.\d+)?)"),
                         ("decodeMs", r"decode (\d+(?:\.\d+)?)"), ("refinementPasses", r"(\d+) refinement")):
        match = re.search(pattern, text)
        if match:
            out[key] = float(match.group(1))
    out["final"] = "final" in text
    out["backend"] = (re.search(r"via ([a-z\-]+)", text) or [None, None])[1]
    return out


def orbit_study(origin: str, token: str, steps: int, timeout: float) -> dict:
    with browser.chromium_case(browser.chromium_executable(None), "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(timeout + 60)
        for domain in ("Page", "Runtime"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": 1600, "height": 985, "deviceScaleFactor": 1, "mobile": False})
        client.command("Page.addScriptToEvaluateOnNewDocument", {"source": "globalThis.__roztAcceptanceClipboard='';"
            "try{Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async t=>{globalThis.__roztAcceptanceClipboard=t;}}});}catch(e){}"})
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={token}"})
        acc.wait_until_ready(client, timeout)
        acc.wait_for_renderer_quiescence(client, 3, timeout)
        time.sleep(8)
        rect = acc.evaluate(client, r"""(() => { const p=document.querySelector('.pane.volume'); const r=p.getBoundingClientRect();
          return {x:r.left+r.width/2, y:r.top+r.height/2}; })()""")
        mouse = lambda kind, x, y, buttons=0: client.command("Input.dispatchMouseEvent", {
            "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1})
        samples = []
        for step in range(steps):
            before = acc.evaluate(client, STATUS_JS)
            x, y = rect["x"], rect["y"]
            started = time.monotonic()
            mouse("mouseMoved", x, y)
            mouse("mousePressed", x, y, 1)
            for i in range(1, 6):
                mouse("mouseMoved", x + 4 * i, y + 2 * i, 1)
                time.sleep(1 / 60)
            mouse("mouseReleased", x + 20, y + 10)
            released = time.monotonic()
            seen, final = [], None
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                text = acc.evaluate(client, STATUS_JS)
                if text != before and text not in seen:
                    seen.append(text)
                    if "final" in text and "Server volume" in text:
                        final = text
                        break
                time.sleep(0.03)
            done = time.monotonic()
            sample = parse_status(final or (seen[-1] if seen else ""))
            sample.update(inputToFinalMs=round(1000 * (done - started), 1),
                          releaseToFinalMs=round(1000 * (done - released), 1),
                          intermediateFrames=len(seen) - (1 if final else 0), reachedFinal=final is not None)
            samples.append(sample)
            time.sleep(0.5)
    summary = {}
    for key in ("inputToFinalMs", "releaseToFinalMs", "totalMs", "gpuMs", "visibleMs", "deliveryMs", "decodeMs",
                "intermediateFrames"):
        values = [s[key] for s in samples if isinstance(s.get(key), (int, float))]
        if values:
            summary[key] = {"median": round(statistics.median(values), 1), "max": round(max(values), 1)}
    summary["finals"] = sum(s["reachedFinal"] for s in samples)
    summary["backend"] = next((s["backend"] for s in samples if s.get("backend")), None)
    return {"summary": summary, "samples": samples}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", required=True)
    parser.add_argument("--base-view", required=True, help="shared view JSON (GET /v1/shared-views/TOKEN)")
    parser.add_argument("--base-origin", required=True, help="server that owns the base view's dataset ids")
    parser.add_argument("--folder", required=True)
    parser.add_argument("--nofield-folder")
    parser.add_argument("--counts", type=int, nargs="+", default=[1, 3, 5, 9])
    parser.add_argument("--orbit-steps", type=int, default=6)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--skip-2d", action="store_true")
    parser.add_argument("--skip-3d", action="store_true")
    parser.add_argument("--out", required=True)
    arguments = parser.parse_args()
    out = pathlib.Path(arguments.out)
    out.mkdir(parents=True, exist_ok=True)
    base = json.load(open(arguments.base_view))
    variants = [("field", arguments.folder)] + ([("nofield", arguments.nofield_folder)] if arguments.nofield_folder else [])
    results = {}
    for variant, folder in variants:
        for count in arguments.counts if variant == "field" else [max(arguments.counts)]:
            name = f"{variant}-{count}"
            token = build_view(base, arguments.base_origin, arguments.origin, folder, count)
            report = out / f"nav-{name}.json"
            if not arguments.skip_2d:
                subprocess.run([sys.executable, str(pathlib.Path(__file__).with_name("pane_interaction_profile.py")),
                            "--origin", arguments.origin, "--shared-view", token, "--report", str(report)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=1500)
            nav = json.loads(report.read_text()) if report.exists() else {}
            orbit = {"summary": None} if arguments.skip_3d else orbit_study(
                arguments.origin, token, arguments.orbit_steps, arguments.timeout)
            results[name] = {"token": token, "nav": {k: nav.get(k) for k in ("zoom", "pan", "crosshair")},
                             "orbit": orbit["summary"]}
            if not arguments.skip_3d:
                (out / f"orbit-{name}.json").write_text(json.dumps(orbit, indent=1))
            (out / "results.json").write_text(json.dumps(results, indent=1))
            print(name, json.dumps(results[name])[:900], flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
