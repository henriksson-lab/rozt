#!/usr/bin/env python3
"""Dependency-free checks for the Chromium fetch-regression verdict logic."""

from __future__ import annotations

import importlib.util
import pathlib
import time
import unittest


SCRIPT = pathlib.Path(__file__).with_name("browser_fetch_regression.py")
SPEC = importlib.util.spec_from_file_location("browser_fetch_regression", SCRIPT)
assert SPEC and SPEC.loader
regression = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(regression)


def passing_outcome() -> dict[str, object]:
    return {
        "failedRequest": {"url": "source-chunks", "postData": "{}"},
        "failedRequestRetried": True,
        "sourceRequestCount": 2,
        "complete": True,
        "recordedStatuses": [
            {"text": "Loading…"},
            {"text": "Loading — retrying…"},
        ],
        "bodyText": "",
        "windowErrors": [],
        "terminal": None,
        "visibleStatuses": [],
    }


class VerdictTests(unittest.TestCase):
    def test_clean_baseline_does_not_require_an_injected_retry(self) -> None:
        outcome = passing_outcome()
        outcome.update(
            faultMode="none",
            failedRequest=None,
            failedRequestRetried=False,
            recordedStatuses=[{"text": "Loading…"}],
        )
        self.assertEqual(regression.validate(outcome), [])

    def test_recovered_retry_passes(self) -> None:
        self.assertEqual(regression.validate(passing_outcome()), [])

    def test_missing_retry_and_terminal_plane_are_reported(self) -> None:
        outcome = passing_outcome()
        outcome.update(
            failedRequestRetried=False,
            complete=False,
            terminal="network reset",
            recordedStatuses=[{"text": "Loading…"}],
        )
        problems = regression.validate(outcome)
        self.assertTrue(any("not retried" in problem for problem in problems))
        self.assertTrue(any("did not settle" in problem for problem in problems))
        self.assertTrue(any("retrying state" in problem for problem in problems))

    def test_secondary_shared_fetch_error_is_forbidden_everywhere(self) -> None:
        outcome = passing_outcome()
        outcome["windowErrors"] = [
            "shared source chunk fetch ended without inserting chunk xyz"
        ]
        problems = regression.validate(outcome)
        self.assertTrue(any("secondary shared-fetch" in problem for problem in problems))


class InterceptionTests(unittest.TestCase):
    def test_exactly_first_source_request_is_reset(self) -> None:
        client = regression.DevTools.__new__(regression.DevTools)
        client.failed_request = None
        client.source_requests = []
        client.api_requests = []
        client.api_responses = []
        client.started_at = time.monotonic()
        client.console_errors = []
        client.fetch_interception_disabled = False
        client.fault_mode = "http-503"
        commands = []
        client.send = lambda method, params=None: commands.append((method, params)) or len(commands)
        network_event = {
            "method": "Network.requestWillBeSent",
            "params": {
                "request": {
                    "url": "http://server/v1/datasets/d/portable/source-chunks",
                    "method": "POST",
                    "postData": '{"batchGeneration":4}',
                }
            },
        }
        event = {
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": "first",
                "request": {
                    "url": "http://server/v1/datasets/d/portable/source-chunks",
                    "method": "POST",
                    "postData": '{"batchGeneration":4}',
                },
            },
        }
        client.handle_event(network_event)
        client.handle_event(event)
        client.handle_event(network_event)
        self.assertEqual(commands[0][0], "Fetch.fulfillRequest")
        self.assertEqual(commands[1][0], "Fetch.disable")
        self.assertEqual(len(client.source_requests), 2)
        self.assertIs(client.failed_request, client.source_requests[0])


if __name__ == "__main__":
    unittest.main()
