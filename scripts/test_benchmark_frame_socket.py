#!/usr/bin/env python3
"""Focused tests for phase-aware WebSocket benchmark summaries."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import benchmark_frame_socket as benchmark


class BenchmarkSummaryTests(unittest.TestCase):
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
