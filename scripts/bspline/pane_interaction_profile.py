#!/usr/bin/env python3
"""Profile 2D pane navigation (wheel zoom, drag pan, crosshair slice steps) on a shared view,
with knot handles shown or hidden. Read-only: nothing is edited.

Reports, per interaction: renderer frame gaps (p50/p95), main-thread busy fraction
(Performance.getMetrics TaskDuration over wall time) and the number of knot handles drawn.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import time

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
from bspline_browser_acceptance import HARDWARE_ARGS, open_deform_tab, press_js, set_edit_knots  # noqa: E402


def handle_count(client) -> int:
    """Knot handles drawn in the 2D panes (SVG circles, or the GL overlay's reported count)."""
    return acc.evaluate(client, r"""(() => {
      const svg=document.querySelectorAll('circle.deformation-knot').length;
      let gl=0; for (const s of document.querySelectorAll('[data-knot-count]')) gl+=Number(s.getAttribute('data-knot-count'))||0;
      return svg+gl; })()""")


def last_response_after(requests: list, input_end: float):
    ends = [entry[2] for entry in requests
            if len(entry) > 2 and entry[2] is not None and "source-chunks" in entry[1]]
    return round(max(ends) - input_end, 1) if ends else None


def requests_summary(requests: list) -> dict:
    kinds: dict[str, int] = {}
    for entry in requests:
        url = entry[1]
        path = url.split("?")[0].split("/v1/")[-1]
        key = "/".join(part if not part.startswith(("ds_", "sv_")) else part[:2] for part in path.split("/")[:4])
        kinds[key] = kinds.get(key, 0) + 1
    return kinds


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", required=True)
    parser.add_argument("--shared-view", required=True)
    parser.add_argument("--handles", choices=("on", "off", "default"), default="default",
                        help="on: Edit knots on for --layer; off: Edit off and Display Knots off")
    parser.add_argument("--layer", help="instance id to edit when --handles on")
    parser.add_argument("--pane", type=int, default=0)
    parser.add_argument("--width", type=int, default=1600)
    parser.add_argument("--height", type=int, default=985)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--baseline", help="report of a handles-off run: fail if any interaction's p50 "
                        "frame gap is above 1.25x that run's plus 10 ms")
    parser.add_argument("--cpu-profile", action="store_true",
                        help="sample the main thread during each interaction (top self/inclusive functions)")
    parser.add_argument("--repeat", type=int, default=1, help="run each interaction this many times")
    parser.add_argument("--local-storage", action="append", default=[], metavar="KEY=VALUE",
                        help="set a localStorage entry before the app loads (e.g. rozt.warpPrepass=off)")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    out: dict = {"sharedView": arguments.shared_view, "handles": arguments.handles}
    with browser.chromium_case(browser.chromium_executable(None), "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(arguments.timeout + 60)
        for domain in ("Page", "Runtime", "Performance"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": arguments.width, "height": arguments.height, "deviceScaleFactor": 1, "mobile": False})
        client.command("Page.addScriptToEvaluateOnNewDocument", {"source": r"""(() => {
          globalThis.__roztAcceptanceClipboard='';
          try { Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async t=>{globalThis.__roztAcceptanceClipboard=t;}}}); } catch(_e) {}
          // Browser frame intervals (main-thread responsiveness), independent of the renderer's
          // own frame ring.
          globalThis.__rafTimes=[]; const tick=(t)=>{ const a=globalThis.__rafTimes; a.push(t); if(a.length>4000) a.splice(0,2000); requestAnimationFrame(tick); };
          requestAnimationFrame(tick);
          const fetch0=globalThis.fetch.bind(globalThis); globalThis.__roztRequests=[];
          globalThis.fetch=(input,init)=>{ const entry=[performance.now(), String(input&&input.url||input), null];
            try { globalThis.__roztRequests.push(entry); } catch(_e) {}
            const done=()=>{ entry[2]=performance.now(); };
            return fetch0(input,init).then(r=>{ r.clone().arrayBuffer().then(done,done); return r; }, e=>{ done(); throw e; }); };
        })();"""})
        for entry in arguments.local_storage:
            key, value = entry.split("=", 1)
            client.command("Page.addScriptToEvaluateOnNewDocument", {"source":
                f"try{{localStorage.setItem({json.dumps(key)},{json.dumps(value)})}}catch(e){{}}"})
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={arguments.shared_view}"})
        out["ready"] = acc.wait_until_ready(client, arguments.timeout)
        acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        if arguments.handles != "default":
            open_deform_tab(client)
            if arguments.layer:
                acc.evaluate(client, f"""(() => {{ const s=document.querySelector('select[aria-label="Layer to deform"]');
                  s.value={json.dumps(arguments.layer)}; s.dispatchEvent(new Event('change',{{bubbles:true}})); }})()""")
            set_edit_knots(client, arguments.handles == "on")
            shown = acc.evaluate(client, r"""[...document.querySelectorAll('.deform-ribbon select.ribbon-menu option')]
              .some(o=>o.textContent.trim()==='✓ Knots')""")
            if arguments.handles == "off" and shown:
                acc.evaluate(client, press_js("Knots"))
            # Back to the View tab so a plain drag pans (Edit knots turns empty-space drags into
            # rectangle selection; pan is measured with the temporary-pan key held instead).
        acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        time.sleep(1.0)
        out["handlesDrawn"] = handle_count(client)
        acc.evaluate(client, "globalThis.__roztTestHooks=false")
        anchors = acc.dom_geometry(client)["anchors"]
        pane = anchors[arguments.pane]
        cx, cy = pane["left"] + pane["width"] / 2, pane["top"] + pane["height"] / 2
        mouse = lambda kind, x, y, buttons=0, **extra: client.command("Input.dispatchMouseEvent", {
            "type": kind, "x": x, "y": y, "button": "left" if kind != "mouseWheel" else "none",
            "buttons": buttons, "clickCount": 1, **extra})
        key = lambda kind, k, code, vk: client.command("Input.dispatchKeyEvent", {
            "type": kind, "key": k, "code": code, "windowsVirtualKeyCode": vk})

        def zoom():
            for direction in (-1, 1):
                for _ in range(10):
                    mouse("mouseWheel", cx, cy, deltaX=0, deltaY=direction * 100)
                    time.sleep(1 / 30)

        def pan():
            # Hold Space (temporary pan) so the drag pans in every mode.
            key("keyDown", " ", "Space", 32)
            mouse("mouseMoved", cx, cy)
            mouse("mousePressed", cx, cy, 1)
            for step in range(1, 41):
                mouse("mouseMoved", cx + 120 * np.sin(step / 40 * np.pi), cy + 60 * np.sin(step / 20 * np.pi), 1)
                time.sleep(1 / 60)
            mouse("mouseReleased", cx, cy, 0)
            key("keyUp", " ", "Space", 32)

        def crosshair():
            mouse("mouseMoved", cx, cy)
            for k in ("w", "s"):
                for _ in range(12):
                    acc.dispatch_slice_step(client, k)
                    time.sleep(1 / 30)

        def profile_summary(profile: dict) -> dict:
            nodes = {node["id"]: node for node in profile["nodes"]}
            parent = {child: node["id"] for node in profile["nodes"] for child in node.get("children", [])}
            self_time: dict[str, float] = {}
            inclusive: dict[str, float] = {}
            for sample, delta in zip(profile.get("samples", []), profile.get("timeDeltas", [])):
                frame = nodes[sample]["callFrame"]
                name = f"{frame.get('functionName') or '(anonymous)'} {frame.get('url', '').split('/')[-1]}"
                self_time[name] = self_time.get(name, 0.0) + delta / 1000.0
                seen, node_id = set(), sample
                while node_id is not None:
                    label = (nodes[node_id]["callFrame"].get("functionName") or "(anonymous)")[:140]
                    if label not in seen:
                        seen.add(label)
                        inclusive[label] = inclusive.get(label, 0.0) + delta / 1000.0
                    node_id = parent.get(node_id)
            busy = sum(v for k, v in self_time.items() if not k.startswith(("(idle)", "(program)", "(garbage")))
            return {"busyMs": round(busy, 1),
                    "gcMs": round(sum(v for k, v in self_time.items() if k.startswith("(garbage")), 1),
                    "programMs": round(self_time.get("(program) ", 0.0), 1),
                    "topSelfMs": sorted(([round(v, 1), k] for k, v in self_time.items()), reverse=True)[:30],
                    "topInclusiveMs": sorted(([round(v, 1), k] for k, v in inclusive.items()), reverse=True)[:80]}

        def settle_timeline(end_monotonic: float) -> dict:
            # Poll only the page's fetch log (cheap) until no request is pending and none started
            # for 1.5 s; the renderer diagnostics are read once afterwards.
            state_js = "[globalThis.__roztRequests.length, globalThis.__roztRequests.filter(e=>e[2]===null).length]"
            last_change, prior = time.monotonic(), None
            deadline = time.monotonic() + arguments.timeout
            while time.monotonic() < deadline:
                count, pending = acc.evaluate(client, state_js)
                if (count, pending) != prior:
                    prior, last_change = (count, pending), time.monotonic()
                elif pending == 0 and time.monotonic() - last_change > 1.5:
                    break
                time.sleep(0.05)
            return {"lastChangeAfterInputMs": round(1000 * max(0.0, last_change - end_monotonic), 1),
                    "changes": [], "diagnostics": None}

        def zoom_in_new_area():
            # Cold tiles: zoom in 8 steps at a point off the centre (new level, new region).
            x, y = cx + pane["width"] * 0.2, cy - pane["height"] * 0.15
            for _ in range(8):
                mouse("mouseWheel", x, y, deltaX=0, deltaY=-100)
                time.sleep(1 / 30)

        def pan_far():
            # Cold tiles at the current (zoomed) level: one long pan.
            key("keyDown", " ", "Space", 32)
            mouse("mouseMoved", cx, cy)
            mouse("mousePressed", cx, cy, 1)
            for step in range(1, 21):
                mouse("mouseMoved", cx - 15 * step, cy - 8 * step, 1)
                time.sleep(1 / 60)
            mouse("mouseReleased", cx - 300, cy - 160, 0)
            key("keyUp", " ", "Space", 32)

        plan = [(name, action) for name, action in (("zoom", zoom), ("pan", pan), ("crosshair", crosshair))
                for _ in range(arguments.repeat)] + [("zoomInCold", zoom_in_new_area), ("panFarCold", pan_far)]
        for index, (name, action) in enumerate(plan):
            if arguments.repeat > 1 and not name.endswith("Cold"):
                name = f"{name}{index % arguments.repeat}"
            before = acc.copy_diagnostics(client)
            requests_before = acc.evaluate(client, "globalThis.__roztRequests.length")
            # The diagnostics keep a ring of recent frames: anchor on the last frame before the
            # interaction rather than on the list length (which stops growing once full).
            anchor = json.dumps((before.get("frames") or [None])[-1], sort_keys=True)
            metrics = lambda: {m["name"]: m["value"] for m in client.command("Performance.getMetrics")["metrics"]}
            m0, t0 = metrics(), time.monotonic()
            raf_start = acc.evaluate(client, "performance.now()")
            if arguments.cpu_profile:
                client.command("Profiler.enable")
                client.command("Profiler.setSamplingInterval", {"interval": 200})
                client.command("Profiler.start")
            action()
            raf_end = acc.evaluate(client, "performance.now()")
            wall = time.monotonic() - t0
            m1 = metrics()
            settled = time.monotonic()
            cpu = profile_summary(client.command("Profiler.stop")["profile"]) if arguments.cpu_profile else None
            timeline = settle_timeline(settled)
            after = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
            all_frames = after.get("frames", [])
            dumped = [json.dumps(frame, sort_keys=True) for frame in all_frames]
            start = max((i for i, text in enumerate(dumped) if text == anchor), default=-1) + 1
            frames = all_frames[start:]
            gaps = [f["gapMs"] for f in frames if f.get("gapMs") is not None]
            raf = acc.evaluate(client, f"(globalThis.__rafTimes||[]).filter(t=>t>={raf_start}&&t<={raf_end})") or []
            raf_gaps = [b - a for a, b in zip(raf, raf[1:])]
            pct = lambda values, p: round(float(np.percentile(values, p)), 1) if values else None
            out[name] = {
                "frames": len(frames),
                "frameGapMs": {"p50": pct(gaps, 50), "p95": pct(gaps, 95)},
                "rafGapMs": {"p50": pct(raf_gaps, 50), "p95": pct(raf_gaps, 95), "max": round(max(raf_gaps), 1) if raf_gaps else None},
                "mainThreadBusy": round((m1.get("TaskDuration", 0) - m0.get("TaskDuration", 0)) / max(wall, 1e-6), 3),
                "scriptMs": round(1000 * (m1.get("ScriptDuration", 0) - m0.get("ScriptDuration", 0)), 1),
                "layoutMs": round(1000 * (m1.get("LayoutDuration", 0) - m0.get("LayoutDuration", 0) + m1.get("RecalcStyleDuration", 0) - m0.get("RecalcStyleDuration", 0)), 1),
                "wallS": round(wall, 2),
                "settleS": round(time.monotonic() - settled, 2),
                "fullResAfterInputMs": timeline["lastChangeAfterInputMs"],
                "settleChanges": timeline["changes"],
                "inputToPresentMs": {"p50": pct([f["inputToPresentMs"] for f in frames if f.get("inputToPresentMs") is not None], 50),
                                     "p95": pct([f["inputToPresentMs"] for f in frames if f.get("inputToPresentMs") is not None], 95)},
                "submitCpuMs": {"p50": pct([f["submitCpuMs"] for f in frames if f.get("submitCpuMs") is not None], 50),
                                "p95": pct([f["submitCpuMs"] for f in frames if f.get("submitCpuMs") is not None], 95)},
                "counters": {k: int(after.get(k, 0) or 0) - int(before.get(k, 0) or 0)
                             for k in ("warpVolumeUploads", "warpFieldUploads", "warpDrawCalls", "textureUploads", "sceneInstalls")},
                "transport": {k: (after.get("transport", {}).get(k, 0) - before.get("transport", {}).get(k, 0))
                              for k, v in (after.get("transport") or {}).items() if isinstance(v, (int, float))},
                "requests": requests_summary(acc.evaluate(client, f"globalThis.__roztRequests.slice({requests_before})") or []),
                # Last tile response after the input ended (performance.now based): the full
                # resolution tiles are installed right after their decode.
                "requestTimeline": [[round(e[0] - raf_end), None if e[2] is None else round(e[2] - raf_end),
                                     e[1].split("?")[0].split("/")[-1]]
                                    for e in (acc.evaluate(client, f"globalThis.__roztRequests.slice({requests_before})") or [])],
                "lastTileResponseAfterInputMs": last_response_after(acc.evaluate(
                    client, f"globalThis.__roztRequests.slice({requests_before})") or [], raf_end),
            }
            if cpu:
                out[name]["cpu"] = cpu
            time.sleep(0.5)
    problems = []
    if arguments.baseline:
        baseline = json.loads(pathlib.Path(arguments.baseline).read_text())
        for name in ("zoom", "pan", "crosshair"):
            if name not in out:
                continue
            for metric in ("frameGapMs", "rafGapMs"):
                mine, theirs = out[name][metric]["p50"], baseline[name].get(metric, {}).get("p50")
                if theirs is None:
                    continue
                if mine is None or mine > 1.25 * theirs + 10.0:
                    problems.append(f"{name}: {metric} p50 {mine} ms vs baseline {theirs} ms")
    out["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
    print(json.dumps({k: {kk: vv for kk, vv in v.items() if kk != "cpu"} if isinstance(v, dict) else v
                      for k, v in out.items() if k not in ("problems",)})[:3000])
    print("PASS" if not problems else "FAIL", problems)
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
