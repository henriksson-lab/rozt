#!/usr/bin/env python3
"""Publish a copy of a shared view grown to N image instances, for many-instance tests
(scripts/test_many_instances_browser.cjs).

Instances beyond the source view's are copies of its instances (cycled from the first non-primary
one) with new instance ids and layer keys, shifted along x by SHIFT_UM so they do not overlap
the originals. Fitting references are dropped (a fitting restores its own member list).

usage: make_many_instances_view.py ORIGIN TOKEN N [SHIFT_UM]   (prints the new view URL)
"""
import json
import sys
import urllib.error
import urllib.parse
import urllib.request


def http(origin, method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(origin + path, data=data, method=method,
                                     headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=120) as reply:
            return json.loads(reply.read() or b"null")
    except urllib.error.HTTPError as error:
        raise SystemExit(f"{method} {path}: HTTP {error.code}: {error.read()[:500]!r}")


def main():
    origin, token, count = sys.argv[1].rstrip("/"), sys.argv[2], int(sys.argv[3])
    shift = float(sys.argv[4]) if len(sys.argv) > 4 else 20000.0
    view = http(origin, "GET", f"/v1/shared-views/{urllib.parse.quote(token)}")
    snapshot = view.get("snapshot", view)
    instances = list(snapshot["imageInstances"])
    layers = list(snapshot["scene"]["layers"])
    channels = list(snapshot["scene"]["channels"])
    by_key = {layer["stableKey"]: layer for layer in layers}
    sources = [i for i in instances if i["instanceId"] != "primary"] or instances
    n = 0
    while len(instances) < count:
        original = sources[n % len(sources)]
        new_id = f"copy_{n}"
        copy = json.loads(json.dumps(original))
        copy["instanceId"] = new_id
        if copy.get("placement"):
            copy["placement"]["translationXyz"][0] += shift
        else:
            copy["translationXyz"][0] += shift
        instances.append(copy)
        old_key = f"image:{original['instanceId']}"
        if old_key in by_key:
            layers.append(dict(by_key[old_key], stableKey=f"image:{new_id}"))
        channels += [dict(c, layerKey=f"image:{new_id}") for c in snapshot["scene"]["channels"]
                     if c["layerKey"] == old_key]
        n += 1
    grown = dict(snapshot, imageInstances=instances,
                 scene=dict(snapshot["scene"], layers=layers, channels=channels))
    grown.pop("fittings", None)
    grown.pop("instanceOverlays", None)
    primary = next(i for i in instances if i["instanceId"] == "primary")
    reply = http(origin, "POST", f"/v1/datasets/{urllib.parse.quote(primary['datasetId'])}/shared-views",
                 {"snapshot": grown})
    print(f"{origin}/?sharedView={reply['token']}")


if __name__ == "__main__":
    main()
