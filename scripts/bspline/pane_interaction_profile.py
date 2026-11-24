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
        })();"""})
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

        for name, action in (("zoom", zoom), ("pan", pan), ("crosshair", crosshair)):
            before = acc.copy_diagnostics(client)
            # The diagnostics keep a ring of recent frames: anchor on the last frame before the
            # interaction rather than on the list length (which stops growing once full).
            anchor = json.dumps((before.get("frames") or [None])[-1], sort_keys=True)
            metrics = lambda: {m["name"]: m["value"] for m in client.command("Performance.getMetrics")["metrics"]}
            m0, t0 = metrics(), time.monotonic()
            raf_start = acc.evaluate(client, "performance.now()")
            action()
            raf_end = acc.evaluate(client, "performance.now()")
            wall = time.monotonic() - t0
            m1 = metrics()
            settled = time.monotonic()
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
            }
            time.sleep(0.5)
    problems = []
    if arguments.baseline:
        baseline = json.loads(pathlib.Path(arguments.baseline).read_text())
        for name in ("zoom", "pan", "crosshair"):
            for metric in ("frameGapMs", "rafGapMs"):
                mine, theirs = out[name][metric]["p50"], baseline[name].get(metric, {}).get("p50")
                if theirs is None:
                    continue
                if mine is None or mine > 1.25 * theirs + 10.0:
                    problems.append(f"{name}: {metric} p50 {mine} ms vs baseline {theirs} ms")
    out["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
    print(json.dumps({k: out[k] for k in ("handles", "handlesDrawn", "zoom", "pan", "crosshair") if k in out}))
    print("PASS" if not problems else "FAIL", problems)
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
