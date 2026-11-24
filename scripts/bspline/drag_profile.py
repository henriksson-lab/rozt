#!/usr/bin/env python3
"""Profile a knot drag in ROZT's retained 2D panes on any shared view.

Opens `--origin/?sharedView=TOKEN` in hardware Chrome, opens the Deform tab, turns on knot
editing and drags the knot nearest the centre of pane `--pane` (0 = first anchor) by `--delta`
CSS px in `--steps` pointer moves at 60 Hz. Reports per-frame input-to-present and submit CPU for
the drag, the renderer's warp/plan/upload counters and the source-chunk requests made during the
drag, and how long the panes take to settle after release.

  python3 scripts/bspline/drag_profile.py --origin http://127.0.0.1:9877 --shared-view sv_... \
      --pane 0 --delta 40 -25 --report /tmp/drag.json
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import time

import numpy as np

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
from bspline_browser_acceptance import HARDWARE_ARGS, knot_handles, open_deform_tab, set_falloff  # noqa: E402

COUNTERS = ("warpVolumeUploads", "warpFieldUploads", "warpDrawCalls", "textureUploads")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    parser.add_argument("--shared-view", required=True)
    parser.add_argument("--pane", type=int, default=0)
    parser.add_argument("--delta", type=float, nargs=2, default=[40.0, -25.0])
    parser.add_argument("--steps", type=int, default=40)
    parser.add_argument("--layer", help="instance id to edit (Deform tab layer picker)")
    parser.add_argument("--falloff", type=float, default=2.0,
                        help="proportional editing radius in knot spacings (the UI default is 2)")
    parser.add_argument("--width", type=int, default=1600)
    parser.add_argument("--height", type=int, default=985)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--cpu-profile", action="store_true", help="sample the main thread during the drag")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    report: dict = {"sharedView": arguments.shared_view, "pane": arguments.pane}
    with browser.chromium_case(browser.chromium_executable(None), "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(arguments.timeout + 30)
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": arguments.width, "height": arguments.height, "deviceScaleFactor": 1, "mobile": False})
        client.command("Page.addScriptToEvaluateOnNewDocument", {"source": r"""(() => {
          globalThis.__roztAcceptanceClipboard='';
          try { Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async t=>{globalThis.__roztAcceptanceClipboard=t;}}}); } catch(_e) {}
          const fetch0=globalThis.fetch.bind(globalThis); globalThis.__roztRequests=[];
          globalThis.fetch=(input,init)=>{ try { globalThis.__roztRequests.push([performance.now(), String(input&&input.url||input)]); } catch(_e) {}
            return fetch0(input,init); };
        })();"""})
        started = time.monotonic()
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={arguments.shared_view}"})
        report["ready"] = acc.wait_until_ready(client, arguments.timeout)
        report["deformTab"] = open_deform_tab(client)
        set_falloff(client, arguments.falloff)
        if arguments.layer:
            acc.evaluate(client, f"""(() => {{ const s=document.querySelector('select[aria-label="Layer to deform"]');
              s.value={json.dumps(arguments.layer)}; s.dispatchEvent(new Event('change',{{bubbles:true}})); }})()""")
        acc.evaluate(client, r"""(() => { const l=[...document.querySelectorAll('.deform-ribbon label')].find(x=>x.textContent.trim()==='Edit knots');
          const i=l&&l.querySelector('input'); if(i&&!i.checked) i.click(); })()""")
        before = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        report["settledS"] = time.monotonic() - started
        anchors = acc.dom_geometry(client)["anchors"]
        pane = anchors[arguments.pane]
        cx, cy = pane["left"] + pane["width"] / 2, pane["top"] + pane["height"] / 2
        knots = [k for k in knot_handles(client)
                 if pane["left"] < k["x"] < pane["left"] + pane["width"] and pane["top"] < k["y"] < pane["top"] + pane["height"]]
        report["knotsInPane"] = len(knots)
        if not knots:
            report["error"] = "no knot handles in the pane"
            pathlib.Path(arguments.report).write_text(json.dumps(report, indent=1))
            print(json.dumps(report))
            return 1
        knot = min(knots, key=lambda k: (k["x"] - cx) ** 2 + (k["y"] - cy) ** 2)
        report["knot"] = knot
        # Anchor on the last frame before the drag (the diagnostics keep a ring of frames).
        anchor = json.dumps((before.get("frames") or [None])[-1], sort_keys=True)
        requests_before = acc.evaluate(client, "globalThis.__roztRequests.length")
        mouse = lambda kind, x, y, buttons: client.command("Input.dispatchMouseEvent", {
            "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1})
        if arguments.cpu_profile:
            client.command("Profiler.enable")
            client.command("Profiler.setSamplingInterval", {"interval": 200})
            client.command("Profiler.start")
        t0 = time.monotonic()
        mouse("mousePressed", knot["x"], knot["y"], 1)
        dx, dy = arguments.delta
        for step in range(1, arguments.steps + 1):
            mouse("mouseMoved", knot["x"] + dx * step / arguments.steps, knot["y"] + dy * step / arguments.steps, 1)
            time.sleep(1 / 60)
        mouse("mouseReleased", knot["x"] + dx, knot["y"] + dy, 0)
        report["dragS"] = time.monotonic() - t0
        if arguments.cpu_profile:
            profile = client.command("Profiler.stop")["profile"]
            nodes = {node["id"]: node for node in profile["nodes"]}
            self_time: dict[str, float] = {}
            deltas = profile.get("timeDeltas", [])
            for sample, delta in zip(profile.get("samples", []), deltas):
                frame = nodes[sample]["callFrame"]
                name = f"{frame.get('functionName') or '(anonymous)'} {frame.get('url', '').split('/')[-1]}"
                self_time[name] = self_time.get(name, 0.0) + delta / 1000.0
            total = sum(self_time.values()) or 1.0
            report["cpuTopSelfMs"] = sorted(([round(v, 1), k] for k, v in self_time.items()), reverse=True)[:25]
            # Inclusive time per function along call stacks (each sample counted once per frame).
            parent = {child: node["id"] for node in profile["nodes"] for child in node.get("children", [])}
            inclusive: dict[str, float] = {}
            for sample, delta in zip(profile.get("samples", []), deltas):
                seen = set()
                node_id = sample
                while node_id is not None:
                    frame = nodes[node_id]["callFrame"]
                    name = (frame.get("functionName") or "(anonymous)")[:120]
                    if name not in seen:
                        seen.add(name)
                        inclusive[name] = inclusive.get(name, 0.0) + delta / 1000.0
                    node_id = parent.get(node_id)
            report["cpuTopInclusiveMs"] = sorted(([round(v, 1), k] for k, v in inclusive.items()), reverse=True)[:60]
            report["cpuTotalMs"] = total
        released = time.monotonic()
        after = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        report["settleAfterReleaseS"] = time.monotonic() - released
        all_frames = after.get("frames", [])
        dumped = [json.dumps(frame, sort_keys=True) for frame in all_frames]
        frames = all_frames[max((i for i, text in enumerate(dumped) if text == anchor), default=-1) + 1:]
        latency = [f["inputToPresentMs"] for f in frames if f.get("inputToPresentMs") is not None]
        submit = [f["submitCpuMs"] for f in frames if f.get("submitCpuMs") is not None]
        gaps = [f["gapMs"] for f in frames if f.get("gapMs") is not None]
        pct = lambda values, p: float(np.percentile(values, p)) if values else None
        report["frames"] = len(frames)
        samples = [v for v in after.get("gpuSamplesMs", [])[-30:] if v]
        report["gpuMs"] = {"p50": pct(samples, 50), "p95": pct(samples, 95), "n": len(samples)}
        report["inputToPresentMs"] = {"p50": pct(latency, 50), "p95": pct(latency, 95), "max": max(latency) if latency else None}
        report["submitCpuMs"] = {"p50": pct(submit, 50), "p95": pct(submit, 95), "max": max(submit) if submit else None}
        report["frameGapMs"] = {"p50": pct(gaps, 50), "p95": pct(gaps, 95)}
        report["counters"] = {name: int(after.get(name, 0) or 0) - int(before.get(name, 0) or 0) for name in COUNTERS}
        transport_before, transport_after = before.get("transport") or {}, after.get("transport") or {}
        report["transport"] = {k: (transport_after.get(k, 0) - transport_before.get(k, 0)) if isinstance(transport_after.get(k), (int, float)) else transport_after.get(k)
                               for k in transport_after if k.startswith(("warp", "plan", "replies", "wire", "decoded"))}
        requests = acc.evaluate(client, f"globalThis.__roztRequests.slice({requests_before})")
        kinds: dict[str, int] = {}
        for _, url in requests:
            path = url.split("?")[0].split("/v1/")[-1]
            key = "/".join(part if not part.startswith("ds_") else "ds" for part in path.split("/")[:4])
            kinds[key] = kinds.get(key, 0) + 1
        report["requestsDuringDragAndSettle"] = kinds
        report["frameSample"] = [{k: f.get(k) for k in ("inputToPresentMs", "submitCpuMs", "gapMs")} for f in frames[:5]]
    pathlib.Path(arguments.report).write_text(json.dumps(report, indent=1))
    print(json.dumps({k: report[k] for k in ("knotsInPane", "dragS", "settleAfterReleaseS", "frames", "gpuMs", "inputToPresentMs",
                                              "submitCpuMs", "frameGapMs", "counters", "requestsDuringDragAndSettle")}, indent=1))
    print(json.dumps(report["transport"]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
