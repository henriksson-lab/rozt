#!/usr/bin/env python3
"""Focused tests for phase-aware WebSocket benchmark summaries."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import benchmark_frame_socket as benchmark


class BenchmarkSummaryTests(unittest.TestCase):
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
            "<HBBII", 4, 1, 0, len(header), 4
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


if __name__ == "__main__":
    unittest.main()
