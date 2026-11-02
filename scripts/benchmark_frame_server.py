#!/usr/bin/env python3
"""Measure a running newvolim frame server without trusting a successful HTTP status alone.

The server's ``Server-Timing: render;dur=…`` value covers its blocking render/encode interval.
This client reports that separately from wall-clock request duration, which also includes queue
wait, loopback/network transfer, and HTTP body read. It validates every response as a PNG before
including it in summary statistics.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import statistics
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass

import benchmark_provenance as provenance


PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
SERVER_TIMING_METRIC = re.compile(
    r'^\s*([A-Za-z0-9_-]+)(?:\s*;\s*dur=([0-9]+(?:\.[0-9]+)?))?'
    r'(?:\s*;\s*desc="([^"]*)")?\s*$'
)


@dataclass(frozen=True)
class Sample:
    end_to_end_ms: float
    render_ms: float
    image_bytes: int
    route: str
    phases_ms: dict[str, float]


def percentile(samples: list[float], value: float) -> float:
    """Nearest-rank percentile, defined even for one requested frame."""
    ordered = sorted(samples)
    index = max(0, min(len(ordered) - 1, math.ceil(len(ordered) * value) - 1))
    return ordered[index]


def frame_sample(
    url: str,
    payload: dict[str, object],
    timeout_seconds: float,
    view_scope: str | None = None,
) -> Sample:
    headers = {"Content-Type": "application/json"}
    if view_scope is not None:
        headers["X-ROZT-View"] = view_scope
    request = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers=headers,
        method="POST",
    )
    started = time.perf_counter()
    try:
        with urllib.request.urlopen(request, timeout=timeout_seconds) as response:
            body = response.read()
            timing = response.headers.get("Server-Timing", "")
            content_type = response.headers.get_content_type()
    except urllib.error.HTTPError as error:
        body = error.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"frame request returned HTTP {error.code}: {body}") from error
    elapsed_ms = (time.perf_counter() - started) * 1_000.0
    metrics: dict[str, tuple[float | None, str | None]] = {}
    for item in timing.split(","):
        match = SERVER_TIMING_METRIC.match(item)
        if match is not None:
            metrics[match.group(1)] = (
                float(match.group(2)) if match.group(2) is not None else None,
                match.group(3),
            )
    is_png = content_type == "image/png" and body.startswith(PNG_SIGNATURE)
    is_webp = (
        content_type == "image/webp"
        and len(body) >= 12
        and body[:4] == b"RIFF"
        and body[8:12] == b"WEBP"
    )
    if not (is_png or is_webp):
        raise RuntimeError(
            f"frame response is not a supported image (content type {content_type!r}, {len(body)} bytes)"
        )
    if "render" not in metrics or metrics["render"][0] is None:
        raise RuntimeError(f"frame response has no parseable render Server-Timing value: {timing!r}")
    return Sample(
        end_to_end_ms=elapsed_ms,
        render_ms=float(metrics["render"][0]),
        image_bytes=len(body),
        route=metrics.get("route", (None, "unknown"))[1] or "unknown",
        phases_ms={
            name: duration
            for name, (duration, _description) in metrics.items()
            if duration is not None and name != "render"
        },
    )


def summary(samples: list[Sample]) -> dict[str, object]:
    def stats(values: list[float]) -> dict[str, float]:
        return {
            "min": min(values),
            "median": statistics.median(values),
            "p95": percentile(values, 0.95),
            "max": max(values),
        }

    phase_names = sorted({name for sample in samples for name in sample.phases_ms})
    return {
        "requests": len(samples),
        "endToEndMs": stats([sample.end_to_end_ms for sample in samples]),
        "renderMs": stats([sample.render_ms for sample in samples]),
        "imageBytes": sorted({sample.image_bytes for sample in samples}),
        "routes": sorted({sample.route for sample in samples}),
        "phasesMs": {
            name: stats([sample.phases_ms[name] for sample in samples if name in sample.phases_ms])
            for name in phase_names
        },
        "samples": [asdict(sample) for sample in samples],
    }


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:9876/v1/frame")
    parser.add_argument("--dataset", required=True, help="configured server dataset name")
    parser.add_argument("--width", type=int, default=192)
    parser.add_argument("--height", type=int, default=144)
    parser.add_argument("--requests", type=int, default=3)
    parser.add_argument("--warmup", type=int, default=0)
    parser.add_argument(
        "--settle-final",
        action="store_true",
        help="after fixed warmups, repeat the base camera until its route reports a final frame",
    )
    parser.add_argument("--max-settle-requests", type=int, default=64)
    parser.add_argument("--timeout-seconds", type=float, default=60.0)
    parser.add_argument("--orbit-x", type=int, default=0)
    parser.add_argument("--orbit-y", type=int, default=0)
    parser.add_argument(
        "--orbit-step-x",
        type=int,
        default=0,
        help="add this many legacy orbit units after each measured frame",
    )
    parser.add_argument(
        "--orbit-step-y",
        type=int,
        default=0,
        help="add this many legacy orbit units after each measured frame",
    )
    parser.add_argument("--zoom", type=float, default=1.0)
    parser.add_argument(
        "--isosurface-value",
        type=float,
        help="render source channel zero as an isosurface through a typed scene snapshot",
    )
    parser.add_argument(
        "--single-channel",
        action="store_true",
        help="render only source channel zero through a typed volume scene snapshot",
    )
    parser.add_argument("--channel-window", default="0,65535")
    parser.add_argument("--channel-opacity", type=float, default=1.0)
    parser.add_argument(
        "--lossy-interactive",
        action="store_true",
        help="request the browser's optional lossy WebP codec for moving frames",
    )
    parser.add_argument(
        "--view-scope",
        help="send the same tab-scoping header as the browser",
    )
    parser.add_argument("--require-route-prefix")
    parser.add_argument("--max-median-render-ms", type=float)
    parser.add_argument(
        "--server-build-id",
        help="exact deployed revision/build ID (or set ROZT_BUILD_ID)",
    )
    parser.add_argument(
        "--server-binary",
        help="exact deployed executable; its SHA-256 becomes the build identity",
    )
    parser.add_argument(
        "--build-profile",
        default="release",
        help="server build profile recorded in provenance (default: release)",
    )
    parser.add_argument(
        "--summary-only",
        action="store_true",
        help="omit individual frame samples from the JSON report",
    )
    arguments = parser.parse_args()
    if arguments.width <= 0 or arguments.height <= 0:
        parser.error("--width and --height must be positive")
    if arguments.requests <= 0:
        parser.error("--requests must be positive")
    if arguments.warmup < 0:
        parser.error("--warmup cannot be negative")
    if arguments.max_settle_requests <= 0:
        parser.error("--max-settle-requests must be positive")
    if arguments.timeout_seconds <= 0:
        parser.error("--timeout-seconds must be positive")
    if not arguments.build_profile.strip():
        parser.error("--build-profile must not be empty")
    try:
        arguments.channel_window = [float(value) for value in arguments.channel_window.split(",")]
    except ValueError:
        parser.error("--channel-window must contain two finite comma-separated numbers")
    if (
        len(arguments.channel_window) != 2
        or not all(math.isfinite(value) for value in arguments.channel_window)
        or arguments.channel_window[0] >= arguments.channel_window[1]
    ):
        parser.error("--channel-window must contain two increasing finite values")
    if not 0.0 <= arguments.channel_opacity <= 1.0:
        parser.error("--channel-opacity must be in 0..=1")
    if arguments.view_scope is not None and not re.fullmatch(
        r"[A-Za-z0-9_-]{1,96}", arguments.view_scope
    ):
        parser.error("--view-scope must be 1-96 ASCII letters, digits, '_' or '-'")
    return arguments


def benchmark_configuration(
    arguments: argparse.Namespace, payload: dict[str, object]
) -> dict[str, object]:
    camera_trace = [
        {
            "orbitX": arguments.orbit_x + index * arguments.orbit_step_x,
            "orbitY": arguments.orbit_y + index * arguments.orbit_step_y,
            "zoom": arguments.zoom,
        }
        for index in range(arguments.requests)
    ]
    return {
        "transport": "http-frame",
        "endpoint": arguments.url,
        "dataset": arguments.dataset,
        "viewport": {"width": arguments.width, "height": arguments.height},
        "cameraTrace": camera_trace,
        "warmupRequests": arguments.warmup,
        "settleFinal": arguments.settle_final,
        "maxSettleRequests": arguments.max_settle_requests,
        "timeoutSeconds": arguments.timeout_seconds,
        "viewScoped": arguments.view_scope is not None,
        "request": payload,
    }


def main() -> int:
    arguments = parse_args()
    payload = {
        "dataset": arguments.dataset,
        "width": arguments.width,
        "height": arguments.height,
        "orbitX": arguments.orbit_x,
        "orbitY": arguments.orbit_y,
        "zoom": arguments.zoom,
        "lossyInteractive": arguments.lossy_interactive,
    }
    if arguments.single_channel or arguments.isosurface_value is not None:
        if arguments.isosurface_value is not None and not math.isfinite(
            arguments.isosurface_value
        ):
            raise ValueError("--isosurface-value must be finite")
        payload["movieScene"] = {
            "camera": {
                "orientation": [0.0, 0.0, 0.0, 1.0],
                "focusXyz": [0.0, 0.0, 0.0],
                "zoom": arguments.zoom,
            },
            "timepoint": 0,
            "channels": [
                {
                    "datasetId": arguments.dataset,
                    "layerKey": "image:primary",
                    "sourceIndexFallback": 0,
                    "enabled": True,
                    "volumeEnabled": True,
                    "color": [1.0, 1.0, 1.0],
                    "window": arguments.channel_window,
                    "opacity": arguments.channel_opacity,
                    "renderingMode": (
                        "isosurface" if arguments.isosurface_value is not None else "volume"
                    ),
                    "isosurfaceValue": (
                        arguments.isosurface_value
                        if arguments.isosurface_value is not None
                        else 0.0
                    ),
                }
            ],
            "layers": [
                {
                    "stableKey": "image:primary",
                    "kind": "image",
                    "sourceDataset": arguments.dataset,
                    "visible": True,
                    "opacity": 1.0,
                }
            ],
        }
    warmup_requests = 0
    for _ in range(arguments.warmup):
        frame_sample(
            arguments.url,
            payload,
            arguments.timeout_seconds,
            arguments.view_scope,
        )
        warmup_requests += 1
    settle_requests = 0
    if arguments.settle_final:
        while settle_requests < arguments.max_settle_requests:
            sample = frame_sample(
                arguments.url,
                payload,
                arguments.timeout_seconds,
                arguments.view_scope,
            )
            settle_requests += 1
            if sample.route.endswith("-final"):
                break
        else:
            raise RuntimeError(
                "base camera did not reach a final route after "
                f"{arguments.max_settle_requests} settle requests"
            )
    samples = []
    for index in range(arguments.requests):
        navigation_payload = dict(payload)
        navigation_payload["orbitX"] = arguments.orbit_x + index * arguments.orbit_step_x
        navigation_payload["orbitY"] = arguments.orbit_y + index * arguments.orbit_step_y
        samples.append(
            frame_sample(
                arguments.url,
                navigation_payload,
                arguments.timeout_seconds,
                arguments.view_scope,
            )
        )
    report = summary(samples)
    report["warmupRequests"] = warmup_requests
    report["settleRequests"] = settle_requests
    report["provenance"] = provenance.benchmark_provenance(
        configuration=benchmark_configuration(arguments, payload),
        build_profile=arguments.build_profile,
        server_build_id=arguments.server_build_id,
        server_binary=arguments.server_binary,
        harness_files=[__file__, provenance.__file__],
    )
    if arguments.summary_only:
        report.pop("samples", None)
    print(json.dumps(report, indent=2, sort_keys=True))
    if arguments.require_route_prefix and any(
        not sample.route.startswith(arguments.require_route_prefix) for sample in samples
    ):
        raise SystemExit(
            f"renderer route did not consistently start with {arguments.require_route_prefix!r}"
        )
    median_render = statistics.median(sample.render_ms for sample in samples)
    if (
        arguments.max_median_render_ms is not None
        and median_render > arguments.max_median_render_ms
    ):
        raise SystemExit(
            f"median render {median_render:.3f} ms exceeds "
            f"{arguments.max_median_render_ms:.3f} ms"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
