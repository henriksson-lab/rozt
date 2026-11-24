#!/usr/bin/env python3
"""The Palace render worker survives a scene that does not fit its cache.

Orbits a large view (which may fail its frames on a small Palace cache), then requires a small
view to render final 3D frames on the same server: before the fix one Palace panic ended the
worker and every later 3D frame failed ("Palace Vulkan worker stopped") until a restart.
Also reports the server log lines about rebuilds, cache growth and stopped workers.

usage: palace_recovery_check.py --origin URL --large TOKEN --small TOKEN --server-log PATH --report OUT
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from perf_study import orbit_study  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--origin", required=True)
    parser.add_argument("--large", required=True)
    parser.add_argument("--small", required=True)
    parser.add_argument("--server-log", required=True)
    parser.add_argument("--steps", type=int, default=4)
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--report", required=True)
    arguments = parser.parse_args()
    out = {"large": orbit_study(arguments.origin, arguments.large, arguments.steps, arguments.timeout)["summary"]}
    out["small"] = orbit_study(arguments.origin, arguments.small, arguments.steps, arguments.timeout)["summary"]
    log = pathlib.Path(arguments.server_log).read_text(errors="replace")
    out["log"] = {
        "workerStopped": log.count("Palace Vulkan worker stopped"),
        "panics": log.count("panicked at"),
        "recoveredPanics": log.count("recovered from a panic"),
        "cacheGrowth": [line for line in log.splitlines() if "Palace GPU cache grows" in line],
        "teardownPanics": log.count("teardown panicked"),
    }
    problems = []
    if out["small"].get("finals", 0) < arguments.steps:
        problems.append(f"small view after the large one: {out['small'].get('finals', 0)} of {arguments.steps} final frames")
    if out["log"]["workerStopped"]:
        problems.append(f"{out['log']['workerStopped']} frames failed with a stopped worker")
    out["problems"] = problems
    pathlib.Path(arguments.report).write_text(json.dumps(out, indent=1))
    print(json.dumps(out)[:1500])
    print("PASS" if not problems else "FAIL", problems)
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
