#!/usr/bin/env python3
"""Measure ROZT's preview/refinement/final WebSocket protocol with no third-party packages."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import math
import os
import socket
import statistics
import struct
import time
import urllib.parse
import urllib.request

import benchmark_provenance as provenance


PERFORMANCE_ARTIFACT_SCHEMA = 1


def send_frame(stream: socket.socket, opcode: int, payload: bytes) -> None:
    mask = os.urandom(4)
    length = len(payload)
    header = bytearray([0x80 | opcode])
    if length < 126:
        header.append(0x80 | length)
    elif length <= 0xFFFF:
        header.append(0x80 | 126)
        header.extend(struct.pack("!H", length))
    else:
        header.append(0x80 | 127)
        header.extend(struct.pack("!Q", length))
    header.extend(mask)
    stream.sendall(header + bytes(value ^ mask[index % 4] for index, value in enumerate(payload)))


def read_exact(stream: socket.socket, length: int) -> bytes:
    result = bytearray()
    while len(result) < length:
        chunk = stream.recv(length - len(result))
        if not chunk:
            raise RuntimeError("WebSocket closed while reading a frame")
        result.extend(chunk)
    return bytes(result)


def read_frame(stream: socket.socket) -> tuple[int, bytes]:
    first, second = read_exact(stream, 2)
    opcode = first & 0x0F
    length = second & 0x7F
    if length == 126:
        length = struct.unpack("!H", read_exact(stream, 2))[0]
    elif length == 127:
        length = struct.unpack("!Q", read_exact(stream, 8))[0]
    mask = read_exact(stream, 4) if second & 0x80 else None
    payload = read_exact(stream, length)
    if mask:
        payload = bytes(value ^ mask[index % 4] for index, value in enumerate(payload))
    return opcode, payload


def bootstrap_view_scope(url: str, timeout: float) -> str:
    """Mint the same server-owned view capability that a browser obtains at startup."""
    parsed = urllib.parse.urlparse(url)
    http_scheme = {"ws": "http", "wss": "https"}.get(parsed.scheme)
    if http_scheme is None:
        raise ValueError("frame URL must use ws:// or wss://")
    auth_url = urllib.parse.urlunparse(
        (http_scheme, parsed.netloc, "/v1/auth/session", "", "", "")
    )
    with urllib.request.urlopen(auth_url, timeout=timeout) as response:
        session = json.load(response)
    scope = session.get("viewSession")
    if not isinstance(scope, str) or not scope:
        raise RuntimeError("auth bootstrap did not return a viewSession")
    return scope


def fetch_layer_sources(url: str, dataset: str, view_scope: str, timeout: float) -> list[dict[str, object]]:
    """Resolve the immutable source authorities required by the installed scene."""
    parsed = urllib.parse.urlparse(url)
    http_scheme = {"ws": "http", "wss": "https"}.get(parsed.scheme)
    if http_scheme is None:
        raise ValueError("frame URL must use ws:// or wss://")
    path = f"/v1/datasets/{urllib.parse.quote(dataset, safe='')}/channels"
    channels_url = urllib.parse.urlunparse((http_scheme, parsed.netloc, path, "", "", ""))
    request = urllib.request.Request(channels_url, headers={"X-ROZT-View": view_scope})
    with urllib.request.urlopen(request, timeout=timeout) as response:
        layers = json.load(response)
    sources = [
        {
            "layerId": layer["layerId"],
            "source": {
                "datasetId": layer["datasetId"],
                "publication": layer["publication"],
                "sourceRevision": layer["sourceRevision"],
                "layerInstance": layer["instanceId"],
                "timepoint": 0,
            },
        }
        for layer in layers
        if layer.get("visible", True)
    ]
    if not sources:
        raise RuntimeError("dataset channel discovery returned no visible source layers")
    return sources


def connect(url: str, timeout: float, view_scope: str | None) -> socket.socket:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "ws":
        raise ValueError("this dependency-free benchmark supports ws:// URLs only")
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    stream = socket.create_connection((host, port), timeout=timeout)
    stream.settimeout(timeout)
    key = base64.b64encode(os.urandom(16)).decode()
    path = parsed.path or "/"
    if parsed.query:
        path += "?" + parsed.query
    scope_header = f"X-ROZT-View: {view_scope}\r\n" if view_scope else ""
    request = (
        f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        f"{scope_header}\r\n"
    )
    stream.sendall(request.encode())
    response = bytearray()
    while b"\r\n\r\n" not in response:
        response.extend(stream.recv(4096))
    header = response.decode("latin1")
    expected = base64.b64encode(
        hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
    ).decode()
    if not header.startswith("HTTP/1.1 101") or expected.lower() not in header.lower():
        raise RuntimeError(f"WebSocket upgrade failed: {header.splitlines()[0]}")
    return stream


VOLUME_HEADER = struct.Struct("<QQQII4BII24f4QIHHQQ")
RENDER_VOLUME_HEADER = struct.Struct("<QQQIIf3f4fBBBB4x")


def percentile(values: list[float], quantile: float) -> float:
    """Nearest-rank percentile, defined for every non-empty sample."""
    ordered = sorted(values)
    index = max(0, min(len(ordered) - 1, math.ceil(len(ordered) * quantile) - 1))
    return ordered[index]


def numeric_stats(values: list[float]) -> dict[str, float]:
    return {
        "min": min(values),
        "median": statistics.median(values),
        "p95": percentile(values, 0.95),
        "max": max(values),
    }


def summarize_frames(report: list[dict[str, object]]) -> dict[str, object]:
    frames = [entry for entry in report if entry.get("type") == "frame"]
    errors = [entry for entry in report if entry.get("type") == "error"]
    warm = frames[1:]
    phase_names = sorted({
        name
        for entry in frames
        for name, value in entry.items()
        if name.endswith("Ms") and isinstance(value, (int, float))
    })

    def phase_summary(entries: list[dict[str, object]]) -> dict[str, object]:
        return {
            name: numeric_stats([
                float(entry[name])
                for entry in entries
                if isinstance(entry.get(name), (int, float))
            ])
            for name in phase_names
            if any(isinstance(entry.get(name), (int, float)) for entry in entries)
        }

    return {
        "presentedFrames": len(frames),
        "errors": len(errors),
        "renderers": sorted({str(entry.get("renderer")) for entry in frames}),
        "progressStates": sorted({str(entry.get("progress")) for entry in frames}),
        "firstFrame": frames[0] if frames else None,
        "allFrames": phase_summary(frames),
        "warmFrames": phase_summary(warm) if warm else {},
        "warmFrameCount": len(warm),
    }


def performance_artifact(
    summary: dict[str, object], scene_class: str, benchmark_identity: dict[str, object]
) -> dict[str, object]:
    """Build a durable, machine-checkable p50/p95 observation for one scene class."""
    warm = summary.get("warmFrames", {})
    assert isinstance(warm, dict)
    metrics = {
        name: {
            "p50Ms": values["median"],
            "p95Ms": values["p95"],
            "maxMs": values["max"],
        }
        for name, values in warm.items()
        if isinstance(values, dict)
        and all(key in values for key in ("median", "p95", "max"))
    }
    return {
        "schemaVersion": PERFORMANCE_ARTIFACT_SCHEMA,
        "sceneClass": scene_class,
        "warmFrameCount": summary.get("warmFrameCount", 0),
        "metrics": metrics,
        "provenance": benchmark_identity,
    }


def check_performance_budget(
    artifact: dict[str, object], budget_document: dict[str, object]
) -> list[str]:
    """Compare an observation to the exact scene-class budget it names."""
    if budget_document.get("schemaVersion") != PERFORMANCE_ARTIFACT_SCHEMA:
        raise ValueError("performance budget has an unsupported schemaVersion")
    scene_class = artifact.get("sceneClass")
    classes = budget_document.get("sceneClasses")
    if not isinstance(classes, dict) or scene_class not in classes:
        raise ValueError(f"performance budget has no scene class {scene_class!r}")
    budget = classes[scene_class]
    if not isinstance(budget, dict):
        raise ValueError(f"performance budget for {scene_class!r} is not an object")
    minimum = int(budget.get("minimumWarmFrames", 0))
    observed_count = int(artifact.get("warmFrameCount", 0))
    problems = []
    if observed_count < minimum:
        problems.append(
            f"{scene_class}: {observed_count} warm frames is below required {minimum}"
        )
    observed_metrics = artifact.get("metrics")
    thresholds = budget.get("metrics")
    if not isinstance(observed_metrics, dict) or not isinstance(thresholds, dict):
        raise ValueError("performance artifact/budget metrics must be objects")
    for metric, limits in thresholds.items():
        if not isinstance(limits, dict):
            raise ValueError(f"performance budget metric {metric!r} is not an object")
        observed = observed_metrics.get(metric)
        if not isinstance(observed, dict):
            problems.append(f"{scene_class}: observation omitted metric {metric}")
            continue
        for percentile_name in ("p50Ms", "p95Ms"):
            maximum = limits.get(percentile_name)
            if maximum is None:
                continue
            maximum = float(maximum)
            actual = float(observed[percentile_name])
            if actual > maximum:
                problems.append(
                    f"{scene_class} {metric} {percentile_name} {actual:.3f} ms "
                    f"exceeds {maximum:.3f} ms"
                )
    return problems


def check_camera_burst(
    report: list[dict[str, object]], request_ids: list[int]
) -> list[str]:
    """Verify active-plus-latest cadence without requiring every camera to render."""
    presented = [
        int(entry["requestId"])
        for entry in report
        if entry.get("type") == "frame" and int(entry.get("requestId", -1)) in request_ids
    ]
    problems = []
    if not request_ids:
        return ["camera burst declared no requests"]
    if len(request_ids) >= 2 and len(presented) < 2:
        problems.append("camera burst discarded every useful in-flight frame before the newest")
    if any(left >= right for left, right in zip(presented, presented[1:])):
        problems.append(f"camera burst presentations are not strictly monotonic: {presented}")
    if not presented or presented[-1] != request_ids[-1]:
        problems.append(
            f"camera burst did not present newest request {request_ids[-1]}: {presented}"
        )
    if len(request_ids) >= 3 and len(presented) >= len(request_ids):
        problems.append("camera burst rendered every intermediate request instead of coalescing")
    return problems


def decode_binary_volume(payload: bytes) -> tuple[dict[str, object], bytes]:
    if len(payload) < 16 or payload[:4] != b"ROZT":
        raise RuntimeError("invalid ROZT binary envelope")
    version, kind, flags, header_len, payload_len = struct.unpack_from("<HBBII", payload, 4)
    if version != 5 or kind != 1 or header_len != VOLUME_HEADER.size:
        raise RuntimeError(
            f"unsupported ROZT binary message version={version} kind={kind} header={header_len}"
        )
    if len(payload) != 16 + header_len + payload_len:
        raise RuntimeError("ROZT binary message length does not match its envelope")
    values = VOLUME_HEADER.unpack_from(payload, 16)
    request_id, view_generation, scene_revision, width, height, codec, progress, renderer, _reserved, color_len, depth_len = values[:11]
    timings = values[11:35]
    chunk_hits, chunk_misses, page_hits, page_misses = values[35:39]
    portable_passes, refinement_passes, _reserved, objects_shown, objects_total = values[39:44]
    if color_len + depth_len != payload_len or bool(flags & 1) != bool(depth_len):
        raise RuntimeError("ROZT binary attachment lengths are inconsistent")
    image = payload[16 + header_len : 16 + header_len + color_len]
    names = [
        "renderMs", "sessionMs", "scenePrepareMs", "annotationProjectionMs", "queueMs", "gpuMs", "resolveMs", "sourceMs",
        "frameGraphMs", "overlayPrepareMs", "annotationProjectBinGpuMs",
        "annotationRasterGpuMs", "annotationResolveGpuMs", "routeMs", "overlayMs", "encodeMs", "refinementMs",
        "refinementGpuMs", "refinementQueueMs", "packageMs", "portablePackMs",
        "portablePrepareMs", "portableSubmitWaitMs", "portableDecodeMs",
    ]
    report: dict[str, object] = dict(zip(names, timings))
    # These phases are siblings inside the server's render interval. Resolve/source/frame-graph
    # and GPU overlay phases are nested inside gpuMs and must not be subtracted again. The
    # remainder exposes planning, scalar/marker conversion, attachment handling and other host
    # work which protocol v5 does not yet name explicitly.
    report["unattributedRenderMs"] = max(
        0.0,
        float(report["renderMs"])
        - sum(
            float(report[name])
            for name in (
                "scenePrepareMs",
                "annotationProjectionMs",
                "gpuMs",
                "overlayMs",
                "encodeMs",
            )
        ),
    )
    report.update(
        {
            "type": "frame",
            "requestId": request_id,
            "viewGeneration": view_generation,
            "sceneRevision": scene_revision,
            "width": width,
            "height": height,
            "mimeType": {1: "image/png", 2: "image/webp", 3: "image/webp"}.get(codec, f"codec-{codec}"),
            "codec": {1: "png", 2: "lossless-webp", 3: "lossy-webp"}.get(codec, f"codec-{codec}"),
            "progress": {1: "preview", 2: "refining", 3: "final"}.get(progress, f"state-{progress}"),
            "renderer": {1: "palace-vulkan", 2: "portable", 3: "vulkan-fallback"}.get(renderer, f"renderer-{renderer}"),
            "chunkCacheHits": chunk_hits,
            "chunkCacheMisses": chunk_misses,
            "pageCacheHits": page_hits,
            "pageCacheMisses": page_misses,
            "portablePasses": portable_passes,
            "refinementPasses": refinement_passes,
            "imageBytes": color_len,
            "depthBytes": depth_len,
            "transportBytes": len(payload),
        }
    )
    if objects_shown != 2**64 - 1:
        report["objectsShown"] = objects_shown
    if objects_total != 2**64 - 1:
        report["objectsTotal"] = objects_total
    return report, image


def receive_reply(stream: socket.socket) -> tuple[dict[str, object], bytes | None]:
    while True:
        opcode, payload = read_frame(stream)
        if opcode == 1:
            reply = json.loads(payload)
            return reply, None
        if opcode == 2:
            return decode_binary_volume(payload)
        if opcode == 8:
            raise RuntimeError("server closed the WebSocket")
        if opcode == 9:
            send_frame(stream, 10, payload)


def rozt_message(kind: int, flags: int, header: bytes, payload: bytes = b"") -> bytes:
    return b"ROZT" + struct.pack("<HBBII", 5, kind, flags, len(header), len(payload)) + header + payload


def msgpack_string(value: str) -> bytes:
    data = value.encode()
    if len(data) <= 31:
        return bytes([0xA0 | len(data)]) + data
    if len(data) <= 0xFF:
        return b"\xD9" + bytes([len(data)]) + data
    if len(data) <= 0xFFFF:
        return b"\xDA" + struct.pack(">H", len(data)) + data
    raise ValueError("benchmark dataset name is too long for its minimal MessagePack encoder")


def msgpack_value(value: object) -> bytes:
    """The small named-MessagePack subset used by the typed scene benchmark."""
    if value is None:
        return b"\xC0"
    if value is False:
        return b"\xC2"
    if value is True:
        return b"\xC3"
    if isinstance(value, str):
        return msgpack_string(value)
    if isinstance(value, float):
        return b"\xCB" + struct.pack(">d", value)
    if isinstance(value, int):
        if 0 <= value <= 0x7F:
            return bytes([value])
        if 0 <= value <= 0xFFFFFFFF:
            return b"\xCE" + struct.pack(">I", value)
        raise ValueError("benchmark MessagePack integer is outside u32")
    if isinstance(value, (list, tuple)):
        if len(value) > 15:
            raise ValueError("benchmark MessagePack array is too long")
        return bytes([0x90 | len(value)]) + b"".join(map(msgpack_value, value))
    if isinstance(value, dict):
        if len(value) > 15:
            raise ValueError("benchmark MessagePack map is too large")
        return bytes([0x80 | len(value)]) + b"".join(
            msgpack_string(str(key)) + msgpack_value(item) for key, item in value.items()
        )
    raise TypeError(f"unsupported benchmark MessagePack value {type(value)!r}")


def set_scene_message(dataset: str, sources: list[dict[str, object]], revision: int = 1,
                      label_3d: str | None = None,
                      label_opacity: float = 0.7, label_surface: bool = False,
                      single_channel: bool = False, legacy_scene: bool = False,
                      channel_window: tuple[float, float] = (0.0, 65535.0)) -> bytes:
    labels: list[dict[str, object]] = []
    if label_3d:
        labels.append({
            "name": label_3d,
            "all": True,
            "selections": [],
            "shaded": True,
            "opacity": label_opacity,
            "surfaceOnly": label_surface,
            "excludeVolumeBoundary": False,
            "t": 0,
        })
    movie_scene = None
    if single_channel:
        movie_scene = {
            "camera": {"orientation": [0.0, 0.0, 0.0, 1.0], "focusXyz": [0.0, 0.0, 0.0], "zoom": 1.0},
            "timepoint": 0,
            "channels": [{
                "datasetId": dataset, "layerKey": "image:primary", "sourceIndexFallback": 0,
                "enabled": True, "volumeEnabled": True, "color": [1.0, 1.0, 1.0],
                "window": list(channel_window), "opacity": 1.0, "renderingMode": "volume",
                "isosurfaceValue": 0.0,
            }],
            "layers": [{"stableKey": "image:primary", "kind": "image",
                        "sourceDataset": dataset, "visible": True, "opacity": 1.0}],
        }
    if legacy_scene:
        scene = {
            "dataset": dataset,
            "object_overlays": [],
            "selected_label_overlays": labels,
            "movie_scene": movie_scene,
            "instance_overlays": [],
        }
    else:
        scene = {
            "wireVersion": 1,
            "sources": sources,
            "objectOverlays": [],
            "selectedLabelOverlays": labels,
            "movieScene": movie_scene,
            "instanceOverlays": [],
        }
    payload = msgpack_value(scene)
    return rozt_message(2, 0, struct.pack("<Q", revision), payload)


def render_message(request: dict[str, object], revision: int = 1) -> bytes:
    request_id = int(request["requestId"])
    intent = {"interactive": 0, "settled": 1, "final": 2}[str(request["renderIntent"])]
    yaw = float(request.get("orbitX", 0)) * 0.01
    pitch = float(request.get("orbitY", 0)) * 0.01
    sy, cy = __import__("math").sin(yaw * 0.5), __import__("math").cos(yaw * 0.5)
    sx, cx = __import__("math").sin(pitch * 0.5), __import__("math").cos(pitch * 0.5)
    orientation = (sx * cy, cx * sy, -sx * sy, cx * cy)
    header = RENDER_VOLUME_HEADER.pack(
        request_id, request_id, revision, int(request["width"]), int(request["height"]),
        float(request["zoom"]), 0.0, 0.0, 0.0, *orientation, intent, 0,
        int(bool(request.get("lossyInteractive", False))),
        int(request.get("interactiveQuality", 0)),
    )
    return rozt_message(3, 0, header)


def benchmark_configuration(
    args: argparse.Namespace,
    requests: list[dict[str, object]],
    sources: list[dict[str, object]],
) -> dict[str, object]:
    return {
        "transport": "binary-frame-websocket-v5",
        "endpoint": args.url,
        "dataset": args.dataset,
        "viewport": {"width": args.width, "height": args.height},
        "preview": {
            "scale": args.preview_scale,
            "count": args.preview_count,
            "only": args.preview_only,
            "burst": args.burst_previews,
            "lossy": args.lossy_preview,
            "lossyQuality": args.lossy_quality if args.lossy_preview else None,
        },
        "cameraTrace": requests,
        "scene": {
            "legacy": args.legacy_scene,
            "sources": sources,
            "singleChannel": args.single_channel,
            "channelWindow": list(args.channel_window),
            "label3d": args.label_3d,
            "labelOpacity": args.label_opacity,
            "labelSurface": args.label_surface,
        },
        "timeoutSeconds": args.timeout_seconds,
        "viewScoped": not args.legacy_scene,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="ws://127.0.0.1:9876/v1/frames")
    parser.add_argument("--dataset", required=True)
    parser.add_argument("--width", type=int, default=1000)
    parser.add_argument("--height", type=int, default=700)
    parser.add_argument("--preview-scale", type=float, default=0.5)
    parser.add_argument("--preview-count", type=int, default=1)
    parser.add_argument(
        "--preview-only",
        action="store_true",
        help="stop after interactive frames instead of requesting full convergence",
    )
    parser.add_argument("--preview-orbit-step", type=int, default=0)
    parser.add_argument("--lossy-preview", action="store_true")
    parser.add_argument(
        "--lossy-quality",
        type=int,
        default=65,
        help="WebP quality for --lossy-preview (35..90; default 65)",
    )
    parser.add_argument(
        "--burst-previews",
        action="store_true",
        help="send all cameras without waiting, exercising bounded active-plus-latest admission",
    )
    parser.add_argument(
        "--require-burst-cadence",
        action="store_true",
        help="require useful monotonic active-plus-latest presentations and coalescing",
    )
    parser.add_argument("--orbit-x", type=int, default=30)
    parser.add_argument("--orbit-y", type=int, default=-20)
    parser.add_argument("--zoom", type=float, default=1.0)
    parser.add_argument("--isosurface-value", type=float)
    parser.add_argument("--channel-window", default="0,65535")
    parser.add_argument("--label-3d", help="render every nonzero identity from this label layer")
    parser.add_argument("--label-opacity", type=float, default=0.7)
    parser.add_argument("--label-surface", action="store_true")
    parser.add_argument("--single-channel", action="store_true")
    parser.add_argument("--timeout-seconds", type=float, default=120.0)
    parser.add_argument(
        "--view-scope",
        help="existing server-issued view scope; default obtains one from /v1/auth/session",
    )
    parser.add_argument(
        "--legacy-scene",
        action="store_true",
        help="use the pre-source-authority scene envelope for checkpoint comparisons",
    )
    parser.add_argument(
        "--summary-only",
        action="store_true",
        help="print cold/warm phase percentiles instead of every frame",
    )
    parser.add_argument(
        "--require-renderer",
        help="fail unless every visible frame uses this renderer",
    )
    parser.add_argument("--max-warm-median-wall-ms", type=float)
    parser.add_argument("--max-warm-median-render-ms", type=float)
    parser.add_argument("--max-warm-p95-wall-ms", type=float)
    parser.add_argument("--max-warm-p95-render-ms", type=float)
    parser.add_argument(
        "--scene-class",
        help="stable class name recorded in a p50/p95 performance artifact",
    )
    parser.add_argument(
        "--performance-budget",
        help="versioned JSON p50/p95 budget; requires --scene-class",
    )
    parser.add_argument(
        "--performance-artifact",
        help="write the versioned observation and exact benchmark provenance as JSON",
    )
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
        "--output-image",
        "--output-png",
        dest="output_image",
        help="write the last received encoded colour frame for codec measurements",
    )
    args = parser.parse_args()
    if not args.build_profile.strip():
        parser.error("--build-profile must not be empty")
    if not 35 <= args.lossy_quality <= 90:
        parser.error("--lossy-quality must be between 35 and 90")
    try:
        channel_window = tuple(float(value) for value in args.channel_window.split(","))
    except ValueError:
        parser.error("--channel-window must contain two finite comma-separated numbers")
    if (
        len(channel_window) != 2
        or not all(math.isfinite(value) for value in channel_window)
        or channel_window[0] >= channel_window[1]
    ):
        parser.error("--channel-window must contain two increasing finite values")
    args.channel_window = channel_window
    for name in (
        "max_warm_median_wall_ms",
        "max_warm_median_render_ms",
        "max_warm_p95_wall_ms",
        "max_warm_p95_render_ms",
    ):
        value = getattr(args, name)
        if value is not None and (not math.isfinite(value) or value <= 0.0):
            parser.error(f"--{name.replace('_', '-')} must be a positive finite number")
    if (args.performance_budget or args.performance_artifact) and not args.scene_class:
        parser.error("--performance-budget/--performance-artifact require --scene-class")
    if args.require_burst_cadence and (not args.burst_previews or args.preview_count < 2):
        parser.error("--require-burst-cadence needs --burst-previews and at least 2 previews")
    view_scope = None if args.legacy_scene else (
        args.view_scope or bootstrap_view_scope(args.url, args.timeout_seconds)
    )
    sources = [] if args.legacy_scene else fetch_layer_sources(
        args.url, args.dataset, view_scope, args.timeout_seconds
    )
    stream = connect(args.url, args.timeout_seconds, view_scope)
    if args.isosurface_value is not None:
        raise ValueError("the dependency-free benchmark supports the default typed scene only")
    send_frame(stream, 2, set_scene_message(
        args.dataset,
        sources,
        label_3d=args.label_3d,
        label_opacity=args.label_opacity,
        label_surface=args.label_surface,
        single_channel=args.single_channel,
        legacy_scene=args.legacy_scene,
        channel_window=args.channel_window,
    ))
    common = {
        "dataset": args.dataset,
        "orbitX": args.orbit_x,
        "orbitY": args.orbit_y,
        "zoom": args.zoom,
        "view": "volume",
    }
    requests = [
        common
        | {
            "requestId": request_id,
            "orbitX": args.orbit_x + (request_id - 1) * args.preview_orbit_step,
            "width": max(1, round(args.width * args.preview_scale)),
            "height": max(1, round(args.height * args.preview_scale)),
            "renderIntent": "interactive",
            "lossyInteractive": args.lossy_preview,
            "interactiveQuality": args.lossy_quality if args.lossy_preview else 0,
        }
        for request_id in range(1, args.preview_count + 1)
    ] + ([] if args.preview_only else [
        common
        | {
            "requestId": args.preview_count + 1,
            "orbitX": args.orbit_x + args.preview_count * args.preview_orbit_step,
            "width": args.width,
            "height": args.height,
            "renderIntent": "final",
        },
    ])
    report: list[dict[str, object]] = []
    image: bytes | None = None
    preview_requests = requests if args.preview_only else requests[:-1]
    final_request = None if args.preview_only else requests[-1]
    if args.burst_previews and preview_requests:
        started = time.perf_counter()
        for request in preview_requests:
            send_frame(stream, 2, render_message(request))
        latest_id = int(preview_requests[-1]["requestId"])
        while True:
            reply, image = receive_reply(stream)
            report.append(
                {
                    key: value
                    for key, value in reply.items()
                    if key not in {"dataBase64", "rayDistancePfmBase64"}
                }
                | {"burstWallMs": (time.perf_counter() - started) * 1000.0}
            )
            if int(reply.get("requestId") or -1) == latest_id:
                break
        pending_requests = [] if final_request is None else [final_request]
    else:
        pending_requests = requests
    for request in pending_requests:
        started = time.perf_counter()
        send_frame(stream, 2, render_message(request))
        while True:
            reply, image = receive_reply(stream)
            report.append(
                {
                    key: value
                    for key, value in reply.items()
                    if key not in {"dataBase64", "rayDistancePfmBase64"}
                }
                | {"wallMs": (time.perf_counter() - started) * 1000.0}
            )
            if request["renderIntent"] != "final" or reply.get("progress") == "final":
                break
    send_frame(stream, 8, b"")
    if args.output_image:
        with open(args.output_image, "wb") as output:
            if image is None:
                raise RuntimeError("last reply did not contain an image")
            output.write(image)
    visible = [entry for entry in report if entry.get("type") == "frame"]
    if not visible or visible[0].get("progress") not in {"preview", "final"}:
        raise RuntimeError(
            "interactive request did not produce one visible frame: "
            + json.dumps(report[-3:], sort_keys=True)
        )
    if not args.preview_only and visible[-1].get("progress") != "final":
        raise RuntimeError("final request did not converge to one final frame")
    if args.require_burst_cadence:
        burst_ids = [int(request["requestId"]) for request in preview_requests]
        burst_problems = check_camera_burst(report, burst_ids)
        if burst_problems:
            raise RuntimeError("camera burst cadence failed: " + "; ".join(burst_problems))
    summary = summarize_frames(report)
    benchmark_identity = provenance.benchmark_provenance(
        configuration=benchmark_configuration(args, requests, sources),
        build_profile=args.build_profile,
        server_build_id=args.server_build_id,
        server_binary=args.server_binary,
        harness_files=[__file__, provenance.__file__],
    )
    summary["provenance"] = benchmark_identity
    artifact = None
    if args.scene_class:
        artifact = performance_artifact(summary, args.scene_class, benchmark_identity)
        summary["performanceArtifact"] = artifact
    if args.performance_artifact:
        with open(args.performance_artifact, "w", encoding="utf-8") as output:
            json.dump(artifact, output, indent=2, sort_keys=True)
            output.write("\n")
    if args.summary_only:
        print(json.dumps(summary, indent=2, sort_keys=True))
    else:
        print(json.dumps(report + [{"type": "benchmarkProvenance", "provenance": benchmark_identity}], indent=2, sort_keys=True))
    if args.require_renderer is not None and summary["renderers"] != [args.require_renderer]:
        raise RuntimeError(
            f"visible renderers {summary['renderers']!r} do not equal required "
            f"renderer {args.require_renderer!r}"
        )
    warm = visible[1:]
    if args.max_warm_median_wall_ms is not None:
        values = [float(entry["wallMs"]) for entry in warm if "wallMs" in entry]
        if not values:
            raise RuntimeError("warm wall threshold needs at least two sequential visible frames")
        median = statistics.median(values)
        if median > args.max_warm_median_wall_ms:
            raise RuntimeError(
                f"warm median wall time {median:.3f} ms exceeds "
                f"{args.max_warm_median_wall_ms:.3f} ms"
            )
    if args.max_warm_median_render_ms is not None:
        values = [float(entry["renderMs"]) for entry in warm if "renderMs" in entry]
        if not values:
            raise RuntimeError("warm render threshold needs at least two visible frames")
        median = statistics.median(values)
        if median > args.max_warm_median_render_ms:
            raise RuntimeError(
                f"warm median render time {median:.3f} ms exceeds "
                f"{args.max_warm_median_render_ms:.3f} ms"
            )
    for argument, metric in (
        ("max_warm_p95_wall_ms", "wallMs"),
        ("max_warm_p95_render_ms", "renderMs"),
    ):
        maximum = getattr(args, argument)
        if maximum is None:
            continue
        values = [float(entry[metric]) for entry in warm if metric in entry]
        if not values:
            raise RuntimeError(f"warm {metric} p95 threshold needs visible warm frames")
        observed = percentile(values, 0.95)
        if observed > maximum:
            raise RuntimeError(
                f"warm {metric} p95 {observed:.3f} ms exceeds {maximum:.3f} ms"
            )
    if args.performance_budget:
        assert artifact is not None
        with open(args.performance_budget, encoding="utf-8") as source:
            budget_document = json.load(source)
        problems = check_performance_budget(artifact, budget_document)
        if problems:
            raise RuntimeError("performance budget failed: " + "; ".join(problems))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
