#!/usr/bin/env python3
"""Focused tests for phase-aware WebSocket benchmark summaries."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest
from argparse import Namespace
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import benchmark_frame_socket as benchmark
import benchmark_frame_server as http_benchmark
import benchmark_provenance as provenance


class BenchmarkSummaryTests(unittest.TestCase):
    def test_provenance_has_exact_binary_and_deterministic_configuration_id(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            binary = root / "newvolim-server"
            binary.write_bytes(b"exact release binary")
            harness = root / "benchmark.py"
            harness.write_text("# fixture\n", encoding="utf-8")
            first = provenance.benchmark_provenance(
                configuration={"viewport": {"width": 10, "height": 20}, "trace": [2, 1]},
                build_profile="release",
                server_build_id=None,
                server_binary=str(binary),
                harness_files=[str(harness)],
            )
            second = provenance.benchmark_provenance(
                configuration={"trace": [2, 1], "viewport": {"height": 20, "width": 10}},
                build_profile="release",
                server_build_id=None,
                server_binary=str(binary),
                harness_files=[str(harness)],
            )

        self.assertEqual(first["configurationId"], second["configurationId"])
        self.assertTrue(first["durableComparison"])
        self.assertEqual(first["serverBuild"]["profile"], "release")
        self.assertRegex(first["serverBuild"]["binarySha256"], r"^sha256:[0-9a-f]{64}$")
        self.assertEqual(first["missingForDurableComparison"], [])

    def test_provenance_never_guesses_remote_server_revision(self) -> None:
        with mock.patch.dict(__import__("os").environ, {}, clear=True):
            result = provenance.benchmark_provenance(
                configuration={"dataset": "fixture"},
                build_profile="release",
                server_build_id=None,
                server_binary=None,
                harness_files=[benchmark.__file__],
            )

        self.assertFalse(result["durableComparison"])
        self.assertIsNone(result["serverBuild"]["id"])
        self.assertEqual(
            result["missingForDurableComparison"],
            ["server build ID or executable SHA-256"],
        )

    def test_socket_configuration_records_exact_camera_trace_and_scene(self) -> None:
        args = Namespace(
            url="ws://host/v1/frames",
            dataset="cells",
            width=800,
            height=600,
            preview_scale=0.5,
            preview_count=2,
            preview_only=True,
            burst_previews=True,
            lossy_preview=True,
            lossy_quality=65,
            legacy_scene=False,
            single_channel=True,
            channel_window=(10.0, 400.0),
            label_3d="nuclei",
            label_opacity=0.6,
            label_surface=True,
            timeout_seconds=30.0,
        )
        requests = [{"requestId": 1, "orbitX": 4, "width": 400, "height": 300}]
        sources = [{"layerId": 7, "source": {"sourceRevision": "sha256:x"}}]

        result = benchmark.benchmark_configuration(args, requests, sources)

        self.assertEqual(result["cameraTrace"], requests)
        self.assertEqual(result["scene"]["channelWindow"], [10.0, 400.0])
        self.assertEqual(result["scene"]["sources"], sources)
        self.assertTrue(result["preview"]["burst"])

    def test_http_configuration_records_every_measured_camera(self) -> None:
        args = Namespace(
            url="http://host/v1/frame",
            dataset="cells",
            width=320,
            height=200,
            orbit_x=3,
            orbit_y=-2,
            orbit_step_x=5,
            orbit_step_y=4,
            zoom=1.5,
            requests=3,
            warmup=2,
            settle_final=True,
            max_settle_requests=9,
            timeout_seconds=45.0,
            view_scope="scope",
        )
        payload = {"dataset": "cells", "width": 320, "height": 200}

        result = http_benchmark.benchmark_configuration(args, payload)

        self.assertEqual(
            result["cameraTrace"],
            [
                {"orbitX": 3, "orbitY": -2, "zoom": 1.5},
                {"orbitX": 8, "orbitY": 2, "zoom": 1.5},
                {"orbitX": 13, "orbitY": 6, "zoom": 1.5},
            ],
        )
        self.assertTrue(result["viewScoped"])

    def test_unattributed_render_formula_excludes_nested_gpu_phases(self) -> None:
        timings = [
            20.0,  # render
            0.5,   # session (outside render sibling accounting)
            1.0,   # scene preparation
            2.0,   # annotation projection
            0.1,   # queue
            10.0,  # GPU worker
            8.0,   # nested resolve
            1.0,   # nested source
            1.0,   # nested frame graph
            0.0, 0.0, 0.0, 0.0,
            0.0,   # portable route
            1.0,   # CPU overlay
            3.0,   # encode
            0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
        ]
        values = [
            1, 1, 1, 2, 2, 2, 3, 1, 0, 4, 0,
            *timings,
            0, 0, 0, 0,
            1, 0, 0, 2**64 - 1, 2**64 - 1,
        ]
        header = benchmark.VOLUME_HEADER.pack(*values)
        payload = b"ROZT" + __import__("struct").pack(
            "<HBBII", 5, 1, 0, len(header), 4
        ) + header + b"RIFF"

        report, _ = benchmark.decode_binary_volume(payload)

        self.assertEqual(report["unattributedRenderMs"], 3.0)

    def test_summary_separates_first_and_warm_frames(self) -> None:
        report = [
            {
                "type": "frame",
                "renderer": "palace-vulkan",
                "progress": "preview",
                "wallMs": 100.0,
                "renderMs": 80.0,
            },
            {
                "type": "frame",
                "renderer": "palace-vulkan",
                "progress": "preview",
                "wallMs": 20.0,
                "renderMs": 18.0,
            },
            {
                "type": "frame",
                "renderer": "palace-vulkan",
                "progress": "preview",
                "wallMs": 30.0,
                "renderMs": 24.0,
            },
        ]

        summary = benchmark.summarize_frames(report)

        self.assertEqual(summary["presentedFrames"], 3)
        self.assertEqual(summary["warmFrameCount"], 2)
        self.assertEqual(summary["firstFrame"]["wallMs"], 100.0)
        self.assertEqual(summary["warmFrames"]["wallMs"]["median"], 25.0)
        self.assertEqual(summary["warmFrames"]["renderMs"]["p95"], 24.0)

    def test_errors_are_counted_but_not_timed_as_frames(self) -> None:
        summary = benchmark.summarize_frames(
            [
                {"type": "error", "wallMs": 500.0},
                {
                    "type": "frame",
                    "renderer": "portable",
                    "progress": "final",
                    "wallMs": 12.0,
                },
            ]
        )

        self.assertEqual(summary["errors"], 1)
        self.assertEqual(summary["presentedFrames"], 1)
        self.assertEqual(summary["allFrames"]["wallMs"]["median"], 12.0)

    def test_scene_class_artifact_pins_p50_p95_and_exact_provenance(self) -> None:
        summary = benchmark.summarize_frames(
            [
                {"type": "frame", "renderer": "palace-vulkan", "progress": "preview", "wallMs": 80.0, "renderMs": 70.0},
                {"type": "frame", "renderer": "palace-vulkan", "progress": "preview", "wallMs": 10.0, "renderMs": 8.0},
                {"type": "frame", "renderer": "palace-vulkan", "progress": "preview", "wallMs": 20.0, "renderMs": 16.0},
            ]
        )
        identity = {"configurationId": "sha256:fixture", "durableComparison": True}

        artifact = benchmark.performance_artifact(summary, "simple-volume", identity)

        self.assertEqual(artifact["schemaVersion"], 1)
        self.assertEqual(artifact["warmFrameCount"], 2)
        self.assertEqual(artifact["metrics"]["wallMs"]["p50Ms"], 15.0)
        self.assertEqual(artifact["metrics"]["wallMs"]["p95Ms"], 20.0)
        self.assertIs(artifact["provenance"], identity)

    def test_scene_class_budget_checks_both_p50_and_p95(self) -> None:
        artifact = {
            "schemaVersion": 1,
            "sceneClass": "simple-volume",
            "warmFrameCount": 24,
            "metrics": {
                "wallMs": {"p50Ms": 18.0, "p95Ms": 26.0, "maxMs": 30.0},
                "renderMs": {"p50Ms": 15.0, "p95Ms": 20.0, "maxMs": 23.0},
            },
            "provenance": {},
        }
        budget = {
            "schemaVersion": 1,
            "sceneClasses": {
                "simple-volume": {
                    "minimumWarmFrames": 25,
                    "metrics": {
                        "wallMs": {"p50Ms": 20.0, "p95Ms": 24.0},
                        "renderMs": {"p50Ms": 18.0, "p95Ms": 22.0},
                    },
                }
            },
        }

        problems = benchmark.check_performance_budget(artifact, budget)

        self.assertEqual(len(problems), 2)
        self.assertTrue(any("below required 25" in problem for problem in problems))
        self.assertTrue(any("wallMs p95Ms" in problem for problem in problems))

    def test_scene_class_budget_refuses_unknown_class(self) -> None:
        with self.assertRaisesRegex(ValueError, "no scene class"):
            benchmark.check_performance_budget(
                {"sceneClass": "combined", "metrics": {}, "warmFrameCount": 25},
                {"schemaVersion": 1, "sceneClasses": {}},
            )

    def test_sixty_camera_burst_keeps_active_and_latest_without_rendering_all(self) -> None:
        report = [
            {"type": "frame", "requestId": 1},
            {"type": "frame", "requestId": 37},
            {"type": "frame", "requestId": 60},
        ]

        self.assertEqual(benchmark.check_camera_burst(report, list(range(1, 61))), [])

    def test_burst_rejects_latest_only_nonmonotonic_and_uncoalesced_results(self) -> None:
        self.assertTrue(
            any(
                "discarded every" in problem
                for problem in benchmark.check_camera_burst(
                    [{"type": "frame", "requestId": 60}], list(range(1, 61))
                )
            )
        )
        self.assertTrue(
            any(
                "not strictly monotonic" in problem
                for problem in benchmark.check_camera_burst(
                    [
                        {"type": "frame", "requestId": 2},
                        {"type": "frame", "requestId": 1},
                        {"type": "frame", "requestId": 3},
                    ],
                    [1, 2, 3],
                )
            )
        )
        self.assertTrue(
            any(
                "rendered every" in problem
                for problem in benchmark.check_camera_burst(
                    [
                        {"type": "frame", "requestId": request_id}
                        for request_id in range(1, 5)
                    ],
                    list(range(1, 5)),
                )
            )
        )


if __name__ == "__main__":
    unittest.main()
