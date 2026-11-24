#!/usr/bin/env python3
"""Read-only real-browser check of a shared view with several displaced image instances.

The view must restore without a restore loop (at most one rebase after a 409), and for every
orthogonal pane, at the initial zoom, after zooming in (mouse wheel at the pane centre) and after
zooming back out: every visible image channel's display colour is drawn in some pane (an
instance that silently stops drawing is caught, not only an empty pane), and no pane loses more
than half of its initial content. Nothing is edited; it is safe against a production server.
"""

from __future__ import annotations

import argparse
import base64
import json
import pathlib
import urllib.request
import sys
import time

import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

import browser_fetch_regression as browser  # noqa: E402
import retained_2d_acceptance as acc  # noqa: E402
from bspline_browser_acceptance import HARDWARE_ARGS, canvas_image, latest_presented  # noqa: E402


def colour_coverage(region: np.ndarray, colours: dict[str, list[int]]) -> dict[str, float]:
    """Fraction of pane pixels whose hue matches each channel colour (bright enough)."""
    pixels = region.reshape(-1, region.shape[-1])[:, :3].astype(np.float64)
    bright = pixels.max(axis=1) > 40
    out = {}
    for name, colour in colours.items():
        c = np.asarray(colour[:3], np.float64)
        c = c / max(np.linalg.norm(c), 1e-9)
        norm = np.linalg.norm(pixels, axis=1)
        cosine = (pixels @ c) / np.maximum(norm, 1e-9)
        out[name] = float((bright & (cosine > 0.97)).mean())
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", required=True)
    parser.add_argument("--shared-view", required=True)
    parser.add_argument("--zoom-steps", type=int, default=6)
    parser.add_argument("--cache-profile", choices=("auto", "low", "balanced", "large"), default="auto",
                        help="client cache profile (balanced = what browsers without navigator.deviceMemory, "
                        "e.g. Firefox, get)")
    parser.add_argument("--settle", type=float, default=10.0,
                        help="seconds to let every instance's first tiles arrive before measuring")
    parser.add_argument("--min-coverage", type=float, default=0.002,
                        help="minimum pane fraction per visible channel colour")
    parser.add_argument("--width", type=int, default=1600)
    parser.add_argument("--height", type=int, default=985)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--save-images")
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    origin = arguments.origin.rstrip("/")
    out: dict = {"origin": origin, "sharedView": arguments.shared_view, "steps": []}
    problems: list[str] = []
    images = pathlib.Path(arguments.save_images) if arguments.save_images else None
    if images:
        images.mkdir(parents=True, exist_ok=True)
    with browser.chromium_case(browser.chromium_executable(None), "none", extra_args=HARDWARE_ARGS) as client:
        client.socket.settimeout(arguments.timeout + 30)
        for domain in ("Page", "Runtime"):
            client.command(f"{domain}.enable")
        client.command("Emulation.setDeviceMetricsOverride",
                       {"width": arguments.width, "height": arguments.height, "deviceScaleFactor": 1, "mobile": False})
        client.command("Page.addScriptToEvaluateOnNewDocument", {"source": r"""(() => {
          globalThis.__roztAcceptanceClipboard='';
          globalThis.__checkErrors=[]; const ce=console.error.bind(console);
          console.error=(...a)=>{ globalThis.__checkErrors.push(a.map(String).join(' ').slice(0,300)); ce(...a); };
          try { Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async t=>{globalThis.__roztAcceptanceClipboard=t;}}}); } catch(_e) {}
          const fetch0=globalThis.fetch.bind(globalThis); globalThis.__restores=[];
          globalThis.fetch=async (input,init)=>{ const url=String(input&&input.url||input); const r=await fetch0(input,init);
            if(/\/layers\/restore$/.test(url)) globalThis.__restores.push(r.status); return r; };
        })();"""})
        if arguments.cache_profile != "auto":
            client.command("Page.addScriptToEvaluateOnNewDocument", {"source":
                f"try{{localStorage.setItem('rozt.cacheProfile','{arguments.cache_profile}')}}catch(e){{}}"})
        client.command("Page.navigate", {"url": f"{origin}/?sharedView={arguments.shared_view}"})
        out["ready"] = acc.wait_until_ready(client, arguments.timeout)
        js = lambda expression: acc.evaluate(client, expression)

        def measure(tag):
            diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
            time.sleep(0.5)
            diagnostics = acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
            canvas = canvas_image(client)
            panes = []
            for scene in latest_presented(diagnostics):
                left, top, width, height = scene["rect"]
                region = canvas[top:top + height, left:left + width]
                coverage = colour_coverage(region, colours)
                panes.append({"pane": scene["semantic"]["plane"], "nonBlack": float((region[..., :3].max(axis=-1) > 24).mean()),
                              "coverage": coverage})
            if images:
                shot = client.command("Page.captureScreenshot", {"format": "png"}).get("data")
                (images / f"{tag}.png").write_bytes(base64.b64decode(shot))
            counters = (diagnostics.get("counters") or {})
            return {"tag": tag, "panes": panes,
                    "warp": {k: counters.get(k) for k in ("warpSeenLayers", "warpLastError", "warpLayers", "warpTiles", "warpIncomplete")}}

        # A server that just restarted may still be loading its catalog: wait for the workspace
        # (orthogonal panes and every instance's layer card) before measuring.
        expected = len(json.loads(urllib.request.urlopen(
            f"{origin}/v1/shared-views/{arguments.shared_view}").read())["snapshot"]["imageInstances"])
        deadline = time.monotonic() + 4 * arguments.timeout
        while time.monotonic() < deadline:
            mounted = js("[document.querySelectorAll('.pane.ortho').length, document.querySelectorAll('.card-title').length]")
            if mounted and mounted[0] > 0 and mounted[1] >= expected:
                break
            time.sleep(1.0)
        out["mounted"] = mounted
        out["expectedInstances"] = expected
        acc.wait_for_renderer_quiescence(client, 3, arguments.timeout)
        time.sleep(arguments.settle)
        # Visible channels and their display colours, from the layer cards.
        colours = js(r"""(() => { const out={};
          for (const leaf of document.querySelectorAll('*')) {
            if (leaf.children.length || !/^C\d+$/.test(leaf.textContent.trim())) continue;
            let row=leaf; while (row && !row.querySelector('input[type=checkbox]')) row=row.parentElement;
            if (!row) continue;
            let card=row; while (card && !card.querySelector(':scope > .card-title, :scope .card-title')) card=card.parentElement;
            const title=card && card.querySelector('.card-title');
            const shown=title && title.querySelector('input[type=checkbox]');
            const box=row.querySelector('input[type=checkbox]');
            const input=row.querySelector('input[type=color]');
            const swatch=[...row.querySelectorAll('*')].find(e=>{const r=e.getBoundingClientRect(), c=getComputedStyle(e).backgroundColor;
              return r.width>4 && r.width<=32 && c && c!=='transparent' && !/rgba\(\d+, \d+, \d+, 0\)/.test(c) && !e.matches('input[type=checkbox]');});
            const colour=input ? input.value : swatch && getComputedStyle(swatch).backgroundColor;
            if (!title || !shown || !shown.checked || !box.checked || !colour) continue;
            out[title.textContent.trim().slice(0,20)+' '+leaf.textContent.trim()]=colour; }
          return out; })()""")
        parse = lambda c: ([int(c[i:i + 2], 16) for i in (1, 3, 5)] if c.startswith("#")
                           else [int(float(v)) for v in c[c.index("(") + 1:c.index(")")].split(",")[:3]])
        colours = {k: parse(v) for k, v in (colours or {}).items()}
        out["channels"] = colours
        first = measure("initial")
        # 3D view: wait for a delivered frame, then require every visible channel's colour in it.
        volume = None
        deadline = time.monotonic() + arguments.timeout
        while time.monotonic() < deadline:
            rect = js(r"""(() => { const p=document.querySelector('.pane.volume'); if(!p) return null;
              const waiting=/waiting for the volume frame|rejected the frame/i.test(p.textContent||'');
              const r=p.getBoundingClientRect(); return {x:r.left,y:r.top,w:r.width,h:r.height,waiting}; })()""")
            if rect and not rect["waiting"]:
                time.sleep(2.0)
                shot = client.command("Page.captureScreenshot", {"format": "png", "clip": {
                    "x": rect["x"], "y": rect["y"], "width": rect["w"], "height": rect["h"], "scale": 1}})["data"]
                import io
                from PIL import Image
                region = np.asarray(Image.open(io.BytesIO(base64.b64decode(shot))).convert("RGB"))
                volume = {"nonBlack": float((region.max(axis=-1) > 40).mean()),
                          "coverage": colour_coverage(region, colours)}
                if images:
                    (images / "volume.png").write_bytes(base64.b64decode(shot))
                break
            time.sleep(1.0)
        out["volume"] = volume
        if volume is None:
            problems.append("3D view delivered no frame")
        else:
            for name, value in volume["coverage"].items():
                if value < arguments.min_coverage:
                    problems.append(f"3D: {name} covers {value:.4f}")
        out["restoreStatuses"] = js("globalThis.__restores")
        out["status"] = js("[...document.querySelectorAll('div,span')].map(d=>d.textContent).find(t=>t.startsWith('Applied shared view'))||null")
        if len(out["restoreStatuses"] or []) > 2 or (out["restoreStatuses"] and out["restoreStatuses"][-1] != 200):
            problems.append(f"layer restore requests {out['restoreStatuses']}")
        out["steps"].append(first)
        anchors = acc.dom_geometry(client)["anchors"]
        for index, anchor in enumerate(anchors):
            cx, cy = anchor["left"] + anchor["width"] / 2, anchor["top"] + anchor["height"] / 2
            for direction, tag in ((-1, "in"), (1, "out")):
                for _ in range(arguments.zoom_steps):
                    client.command("Input.dispatchMouseEvent", {"type": "mouseWheel", "x": cx, "y": cy,
                                                                "deltaX": 0, "deltaY": direction * 120})
                    time.sleep(0.15)
                out["steps"].append(measure(f"pane{index}-{tag}"))
        initial = {pane["pane"]: pane["nonBlack"] for pane in first["panes"]}
        if not colours:
            problems.append("no visible image channel found in the layer cards")
        cards = js("document.querySelectorAll('.card-title').length")
        out["layerCards"] = cards
        instances = len({name.rsplit(' ', 1)[0] for name in colours})
        if instances < max(cards or 0, expected):
            problems.append(f"{expected} instances in the view, {cards} layer cards, visible channels for {instances}")
        for step in out["steps"]:
            # Every visible instance channel shows in some pane (a pane may legitimately miss
            # an image that its cut does not cross).
            for name in colours:
                best = max((pane["coverage"].get(name, 0.0) for pane in step["panes"]), default=0.0)
                if best < arguments.min_coverage:
                    problems.append(f"{step['tag']}: {name} is not drawn in any pane ({best:.4f})")
            # Zooming must not lose a pane's content (zooming in on tissue only adds pixels).
            for pane in step["panes"]:
                before = initial.get(pane["pane"], 0.0)
                if pane["nonBlack"] < 0.01 or pane["nonBlack"] < 0.5 * before:
                    problems.append(f"{step['tag']} {pane['pane']}: content {pane['nonBlack']:.4f} (initial {before:.4f})")
        errors = js("[...new Set(globalThis.__checkErrors||[])].slice(0,10)") or []
        out["consoleErrors"] = errors
        for error in errors:
            if "GPU" in error or "budget" in error or "renderer" in error.lower():
                problems.append(f"console error: {error}")
    out["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
    print(json.dumps({"channels": out.get("channels"), "restores": out.get("restoreStatuses"), "status": out.get("status"),
                      "problems": problems[:40]}))
    print("PASS" if not problems else "FAIL", len(problems))
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
