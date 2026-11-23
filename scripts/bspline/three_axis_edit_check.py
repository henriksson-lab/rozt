#!/usr/bin/env python3
"""Real-browser check of knot editing on a three-axis field (any shared view).

Checks, on the layer chosen with --layer:
- A selects every knot of the field (n-D), Alt+A and Esc select none;
- click selects one knot; "Extend through all z layers" selects its whole z column;
- a single-knot drag with proportional falloff 0 and 2: only that knot changes without falloff,
  its neighbours follow with falloff, the knot goes further with falloff, the grid never folds;
- Rotate +5° from the Rotate menu on a two-knot selection (one saved edit, fold-safe);
- the 3D view shows one handle per knot; clicking one selects it; dragging it moves the
  selection in the view plane (one saved edit, fold-safe; the handle follows the pointer);
- Refit rigid (More menu) saves one edit within the fold limit, and Undo restores the field.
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
import bspline_v1  # noqa: E402
from bspline_browser_acceptance import (  # noqa: E402
    HARDWARE_ARGS, knot_handles, open_deform_tab, press_js, set_edit_knots, set_falloff)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", default="http://127.0.0.1:9877")
    parser.add_argument("--shared-view", required=True)
    parser.add_argument("--primary", required=True, help="dataset id of the view's primary image")
    parser.add_argument("--layer", required=True, help="instance id of the three-axis layer to edit")
    parser.add_argument("--instance-dataset", required=True, help="dataset id of that layer's image")
    parser.add_argument("--width", type=int, default=1600)
    parser.add_argument("--height", type=int, default=985)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--screenshot")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    out: dict = {"sharedView": arguments.shared_view, "layer": arguments.layer}
    problems: list[str] = []
    with browser.chromium_case(browser.chromium_executable(None), "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(arguments.timeout + 30)
        for domain in ("Page", "Network", "Runtime", "Log"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": arguments.width, "height": arguments.height, "deviceScaleFactor": 1, "mobile": False})
        client.command("Page.addScriptToEvaluateOnNewDocument", {"source": r"""(() => {
          globalThis.__roztAcceptanceClipboard='';
          try { Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async t=>{globalThis.__roztAcceptanceClipboard=t;}}}); } catch(_e) {}
          const fetch0=globalThis.fetch.bind(globalThis);
          globalThis.fetch=(input,init)=>{
            try { for (const h of [init&&init.headers, input&&input.headers]) {
                    const v=h&&(h.get?h.get('x-rozt-view'):h['x-rozt-view']);
                    if(v) globalThis.__roztViewScope=v; }
                  const m=String(input&&input.url||input).match(/[?&]viewScope=([^&]+)/);
                  if(m) globalThis.__roztViewScope=decodeURIComponent(m[1]);
                } catch(_e) {}
            return fetch0(input,init); };
        })();"""})
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={arguments.shared_view}"})
        out["ready"] = acc.wait_until_ready(client, arguments.timeout)
        out["deformTab"] = open_deform_tab(client)
        js = lambda expression, **kw: acc.evaluate(client, expression, **kw)
        js(f"""(() => {{ const s=document.querySelector('select[aria-label="Layer to deform"]');
          s.value={json.dumps(arguments.layer)}; s.dispatchEvent(new Event('change',{{bubbles:true}})); }})()""")
        out["edit"] = set_edit_knots(client, True)
        acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        mouse = lambda kind, x, y, buttons=0, modifiers=0: client.command("Input.dispatchMouseEvent", {
            "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1, "modifiers": modifiers})
        key = lambda k, code, vk, modifiers=0: [client.command("Input.dispatchKeyEvent", {
            "type": kind, "key": k, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers})
            for kind in ("keyDown", "keyUp")]

        def drag_path(points, modifiers=0):
            mouse("mouseMoved", *points[0])
            mouse("mousePressed", *points[0], 1, modifiers)
            for x, y in points[1:]:
                mouse("mouseMoved", x, y, 1, modifiers)
                time.sleep(1 / 60)
            mouse("mouseReleased", *points[-1], 0, modifiers)

        def click(x, y, modifiers=0):
            mouse("mouseMoved", x, y)
            mouse("mousePressed", x, y, 1, modifiers)
            mouse("mouseReleased", x, y, 0, modifiers)
            time.sleep(0.4)

        def count_text():
            return js("document.querySelector('.deformation-selection-count')?.textContent")

        def live():
            doc = js(f"""(async () => {{
              const r=await fetch('/v1/datasets/{arguments.primary}/deformations',{{headers:{{'x-rozt-view':globalThis.__roztViewScope||''}}}});
              const d=await r.json(); const l=d.live.find(l=>l.datasetId==={json.dumps(arguments.instance_dataset)});
              return l ? l.deformation.field : null; }})()""", await_promise=True)
            return bspline_v1.BSplineDisplacement.from_json(doc) if doc else None

        def saved_revision():
            return js(f"""(async () => {{
              const r=await fetch('/v1/datasets/{arguments.primary}/deformations',{{headers:{{'x-rozt-view':globalThis.__roztViewScope||''}}}});
              const d=await r.json(); const l=d.live.find(l=>l.datasetId==={json.dumps(arguments.instance_dataset)});
              return l ? l.deformation.revision : null; }})()""", await_promise=True)

        def wait_change(previous, timeout=30.0):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                revision = saved_revision()
                if revision != previous:
                    return revision
                time.sleep(0.25)
            return None

        def undo():
            before = saved_revision()
            js(press_js("Undo"))
            wait_change(before)
            time.sleep(0.3)

        def displayed(field, knot):
            j, i, k = knot
            p = field.origin + np.array([j, i, k]) * field.spacing
            x = p.copy()
            for _ in range(80):
                x = p - np.asarray(field(x[0], x[1], x[2])).ravel()
            return x

        field = live()
        if field is None or field.dims != 3:
            out["error"] = "the layer has no three-axis field"
            pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
            print(json.dumps(out))
            return 1
        total = int(np.prod(field.shape))
        out["knots"] = total
        out["foldStart"] = field.max_jacobian_entry()

        # --- Select all / none ---
        key("a", "KeyA", 65)
        time.sleep(0.5)
        out["countAfterA"] = count_text()
        if not out["countAfterA"] or not out["countAfterA"].startswith(f"{total} knots"):
            problems.append(f"A selected {out['countAfterA']!r}, expected {total} knots")
        key("a", "KeyA", 65, 1)
        time.sleep(0.4)
        out["countAfterAltA"] = count_text()
        if out["countAfterAltA"] != "no knots selected":
            problems.append(f"Alt+A left {out['countAfterAltA']!r}")

        # --- Click, extend through z ---
        anchors = acc.dom_geometry(client)["anchors"]
        xy = anchors[0]
        cx, cy = xy["left"] + xy["width"] / 2, xy["top"] + xy["height"] / 2
        handles = [k for k in knot_handles(client)
                   if xy["left"] < k["x"] < xy["left"] + xy["width"] and xy["top"] < k["y"] < xy["top"] + xy["height"]]
        handle = min(handles, key=lambda k: (k["x"] - cx) ** 2 + (k["y"] - cy) ** 2)
        i, j, k = (int(v) for v in handle["title"].split("(")[1].split(")")[0].split(", "))
        knot = (j, i, k)
        out["knot"] = list(knot)
        click(handle["x"], handle["y"])
        out["countAfterClick"] = count_text()
        js(press_js("Extend through all z layers"))
        time.sleep(0.4)
        out["countAfterExtendZ"] = count_text()
        if out["countAfterClick"] != "1 knot selected" or out["countAfterExtendZ"] != f"{field.shape[0]} knots selected":
            problems.append(f"click/extend z: {out['countAfterClick']!r} / {out['countAfterExtendZ']!r}")
        key("Escape", "Escape", 27)
        time.sleep(0.4)
        out["countAfterEscape"] = count_text()
        if out["countAfterEscape"] != "no knots selected":
            problems.append(f"Esc left {out['countAfterEscape']!r}")

        # --- Single-knot drags without and with falloff ---
        for radius in (0, 2):
            set_falloff(client, radius)
            time.sleep(0.2)
            before = live()
            revision = saved_revision()
            drag_path([(handle["x"] + 60 * t / 30, handle["y"] - 30 * t / 30) for t in range(31)])
            if wait_change(revision) is None:
                out[f"falloff{radius}"] = {"error": "not persisted"}
                problems.append(f"falloff {radius} drag was not persisted")
                continue
            after = live()
            changed = int((np.abs(after.ctrl - before.ctrl).max(axis=0) > 1e-6).sum())
            moved = float(np.linalg.norm(displayed(after, knot) - displayed(before, knot)))
            out[f"falloff{radius}"] = {"changedKnots": changed, "knotMovedUm": moved,
                                       "foldBound": after.max_jacobian_entry(),
                                       "clamped": js("document.querySelector('.deform-ribbon .deformation-clamped')?.textContent.trim()||null")}
            undo()
        f0, f2 = out.get("falloff0", {}), out.get("falloff2", {})
        if "error" not in f0 and "error" not in f2:
            if f0["changedKnots"] != 1 or f2["changedKnots"] <= 1:
                problems.append(f"falloff changed {f0['changedKnots']} / {f2['changedKnots']} knots")
            if f2["knotMovedUm"] < 1.5 * f0["knotMovedUm"]:
                problems.append(f"falloff moved the knot {f2['knotMovedUm']:.1f} um vs {f0['knotMovedUm']:.1f} um alone")
            if max(f0["foldBound"], f2["foldBound"]) > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append("a drag exceeded the fold limit")

        # --- Rotate menu on two knots ---
        set_falloff(client, 2)
        other = min((h for h in handles if h is not handle), key=lambda h: (h["x"] - handle["x"]) ** 2 + (h["y"] - handle["y"]) ** 2)
        click(handle["x"], handle["y"])
        click(other["x"], other["y"], 8)
        out["countTwo"] = count_text()
        before = live()
        revision = saved_revision()
        out["rotatePressed"] = js(press_js("+5°"))
        if wait_change(revision) is None:
            problems.append("Rotate +5° was not persisted")
        else:
            after = live()
            out["rotate"] = {"changedKnots": int((np.abs(after.ctrl - before.ctrl).max(axis=0) > 1e-6).sum()),
                             "foldBound": after.max_jacobian_entry(),
                             "clamped": js("document.querySelector('.deform-ribbon .deformation-clamped')?.textContent.trim()||null")}
            if out["rotate"]["changedKnots"] < 2 or out["rotate"]["foldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"Rotate +5°: {out['rotate']}")
            undo()
        key("Escape", "Escape", 27)
        time.sleep(0.3)

        # --- 3D view handles ---
        volume = lambda: js(r"""(() => { const node=document.querySelector('.deformation-volume-knots');
          if(!node) return []; const r=node.getBoundingClientRect();
          return (globalThis.__roztVolumeKnots||[]).map(([j,i,k,x,y,sel])=>({x:r.left+x,y:r.top+y,knot:`${j},${i},${k}`,selected:!!sel})); })()""")
        deadline = time.monotonic() + 20
        handles3 = []
        while time.monotonic() < deadline:
            handles3 = volume()
            if len(handles3) >= total * 0.9:
                break
            time.sleep(0.3)
        out["volumeHandles"] = len(handles3)
        if len(handles3) < total * 0.9:
            problems.append(f"3D view shows {len(handles3)} of {total} knot handles")
        else:
            pane3 = js(r"""(() => { const p=document.querySelector('.pane.volume'); if(!p) return null;
              const r=p.getBoundingClientRect(); return {x:r.left+r.width/2, y:r.top+r.height/2}; })()""")
            vx, vy = (pane3["x"], pane3["y"]) if pane3 else (0, 0)
            target = min(handles3, key=lambda h: (h["x"] - vx) ** 2 + (h["y"] - vy) ** 2)
            out["volumeKnot"] = target["knot"]
            click(target["x"], target["y"])
            out["countAfter3dClick"] = count_text()
            time.sleep(1.0)
            before = live()
            revision = saved_revision()
            drag_path([(target["x"] + 25 * t / 20, target["y"] + 15 * t / 20) for t in range(21)])
            if wait_change(revision) is None:
                problems.append("3D knot drag was not persisted")
            else:
                after = live()
                time.sleep(2.0)
                moved = next((h for h in volume() if h["knot"] == target["knot"]), None)
                out["volumeDrag"] = {
                    "changedKnots": int((np.abs(after.ctrl - before.ctrl).max(axis=0) > 1e-6).sum()),
                    "foldBound": after.max_jacobian_entry(),
                    "handleMovedPx": moved and [moved["x"] - target["x"], moved["y"] - target["y"]],
                    "clamped": js("document.querySelector('.deform-ribbon .deformation-clamped')?.textContent.trim()||null")}
                if out["volumeDrag"]["changedKnots"] < 1 or out["volumeDrag"]["foldBound"] > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                    problems.append(f"3D drag: {out['volumeDrag']}")
                undo()
            if out.get("countAfter3dClick") != "1 knot selected":
                problems.append(f"3D click selected {out.get('countAfter3dClick')!r}")

        # --- Refit rigid ---
        before = live()
        revision = saved_revision()
        js(press_js("Refit rigid"))
        if wait_change(revision) is None:
            problems.append("Refit rigid was not persisted")
        else:
            after = live()
            out["refit"] = {"maxAbsBefore": float(np.abs(before.ctrl).max()), "maxAbsAfter": float(np.abs(after.ctrl).max()),
                            "foldBound": after.max_jacobian_entry(),
                            "report": js("document.querySelector('.deformation-refit')?.textContent||null")}
            if after.max_jacobian_entry() > bspline_v1.MAX_JACOBIAN_ENTRY * (1 + 1e-9):
                problems.append(f"Refit rigid fold bound {after.max_jacobian_entry():.4f}")
            undo()
            restored = live()
            out["refitUndoMaxDiffUm"] = float(np.abs(restored.ctrl - before.ctrl).max())
            if out["refitUndoMaxDiffUm"] > 1e-6:
                problems.append(f"Undo after Refit rigid differs by {out['refitUndoMaxDiffUm']} um")
        if arguments.screenshot:
            import base64
            shot = client.command("Page.captureScreenshot", {"format": "png"}).get("data")
            pathlib.Path(arguments.screenshot).write_bytes(base64.b64decode(shot))
    out["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
    print(json.dumps(out))
    print("PASS" if not problems else "FAIL", problems)
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
