#!/usr/bin/env python3
"""Exercise cache-cold raw-plane retry recovery in a real Chromium tab.

The default run first opens each dataset normally, then uses Chrome DevTools Protocol
request interception to return one transient 503 for exactly the first source-plane chunk
request: a content-addressed ``GET .../content/{revision}/source-chunks/...`` or, for sources
without a content revision, a session ``POST .../portable/source-chunks``.  ``--fault reset`` is an optional diagnostic: old
Chrome versions can poison their origin pool after a synthetic CDP connection reset,
so it is not the default recovery oracle.  An injected mutation observer records pane
state transitions, making success event-based rather than dependent on a fixed sleep.
Each case gets a fresh browser profile and therefore an empty HTTP/browser cache.

Requires an installed Chromium/Chrome and the small ``websocket-client`` Python
package.  It does not need Playwright, Selenium, or a browser driver.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import json
import pathlib
import shutil
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request

try:
    import websocket
except ImportError as error:  # pragma: no cover - environment diagnostic
    raise SystemExit(
        "browser regression needs the 'websocket-client' Python package"
    ) from error


DEFAULT_DATASETS = (
    "2079_merged_registered",
    "2079_R1",
    "bjorn-2466-center",
)
# Source-plane chunks travel on two routes: the stateless content-addressed GET
# `/v1/datasets/{dataset}/content/{revision}/source-chunks/{level}/{channel}/{timepoint}/{plane}/{cut}`
# (the normal case) and the session POST `/v1/datasets/{dataset}/portable/source-chunks`.
SOURCE_CHUNK_ROUTE = "/portable/source-chunks"
CONTENT_SOURCE_CHUNK_SEGMENT = "/source-chunks/"
# CDP Fetch pattern covering both routes.
SOURCE_CHUNK_URL_PATTERN = "*/source-chunks*"


def is_source_chunk_url(url: str) -> bool:
    path = urllib.parse.urlsplit(url).path
    return path.endswith(SOURCE_CHUNK_ROUTE) or (
        "/content/" in path and CONTENT_SOURCE_CHUNK_SEGMENT in path
    )


def source_chunk_request(request: dict[str, object]) -> dict[str, object]:
    """The semantic fields of one source-plane chunk request, from either route.

    A session POST carries them in its JSON body. A content GET names the dataset, content
    revision, level, channel, array timepoint, plane and cut in its path, and the chunks in its
    query; it names no view session, layer instance or publication.
    """
    url = str(request.get("url", ""))
    parts = urllib.parse.urlsplit(url)
    segments = [urllib.parse.unquote(part) for part in parts.path.split("/")]
    if "content" in segments and "source-chunks" in segments:
        try:
            dataset = segments[segments.index("datasets") + 1]
            revision = segments[segments.index("content") + 1]
            level, channel, timepoint, plane, cut = segments[
                segments.index("source-chunks") + 1 : segments.index("source-chunks") + 6
            ]
            query = urllib.parse.parse_qs(parts.query)
            return {
                "route": "content",
                "source": {"datasetId": dataset, "timepoint": int(timepoint)},
                "contentRevision": revision,
                "level": int(level),
                "sourceIndex": int(channel),
                "plane": plane,
                "cut": int(cut),
                "chunks": (query.get("chunks") or query.get("regions") or [None])[0],
                "slab": (query.get("slab") or [None])[0],
            }
        except (ValueError, IndexError):
            return {}
    try:
        body = json.loads(str(request.get("postData", "")))
    except (TypeError, ValueError):
        return {}
    if not isinstance(body, dict):
        return {}
    return {"route": "session", **body}
FORBIDDEN_SECONDARY_ERROR = "shared source chunk fetch ended"


def chromium_executable(explicit: str | None) -> str:
    candidates = [explicit] if explicit else []
    # Prefer a normal Chrome installation over distro snap launchers. Snap's
    # ``chromium`` wrapper cannot enter its confinement inside many CI containers,
    # even though a directly runnable Chrome is installed alongside it.
    candidates.extend(("google-chrome", "chromium-browser", "chromium"))
    for candidate in candidates:
        if candidate and shutil.which(candidate):
            return shutil.which(candidate) or candidate
    raise SystemExit("no Chromium/Chrome executable was found")


def read_json(url: str, *, method: str = "GET") -> object:
    request = urllib.request.Request(url, method=method)
    with urllib.request.urlopen(request, timeout=5) as response:
        return json.load(response)


class DevTools:
    def __init__(self, url: str, fault_mode: str = "none") -> None:
        self.socket = websocket.create_connection(
            url, timeout=30, suppress_origin=True, enable_multithread=False
        )
        self.next_id = 1
        self.started_at = time.monotonic()
        self.failed_request: dict[str, object] | None = None
        # Acceptance-only deterministic slow-refinement hook. When armed, the request following
        # the injected fault remains paused at the source-chunk route until the harness samples
        # the admitted front and explicitly releases it. Other API traffic is unaffected.
        self.hold_retry_after_fault = False
        self.held_retry_request: dict[str, object] | None = None
        self.held_retry_request_id: str | None = None
        self.source_requests: list[dict[str, object]] = []
        self.api_requests: list[dict[str, object]] = []
        self.api_responses: list[dict[str, object]] = []
        self.console_errors: list[str] = []
        self.fetch_interception_disabled = False
        self.fault_mode = fault_mode

    def close(self) -> None:
        self.socket.close()

    def send(self, method: str, params: dict[str, object] | None = None) -> int:
        message_id = self.next_id
        self.next_id += 1
        self.socket.send(
            json.dumps({"id": message_id, "method": method, "params": params or {}})
        )
        return message_id

    def command(
        self, method: str, params: dict[str, object] | None = None
    ) -> dict[str, object]:
        message_id = self.send(method, params)
        while True:
            message = json.loads(self.socket.recv())
            if message.get("id") == message_id:
                if "error" in message:
                    raise RuntimeError(f"CDP {method} failed: {message['error']}")
                return message.get("result", {})
            self.handle_event(message)

    def handle_event(self, message: dict[str, object]) -> None:
        method = message.get("method")
        params = message.get("params", {})
        if method == "Network.requestWillBeSent":
            assert isinstance(params, dict)
            request = params.get("request", {})
            assert isinstance(request, dict)
            url = str(request.get("url", ""))
            if "/v1/" in url:
                self.api_requests.append(
                    {
                        "url": url,
                        "method": request.get("method"),
                        "atMs": (time.monotonic() - self.started_at) * 1000,
                    }
                )
            if is_source_chunk_url(url):
                headers = request.get("headers", {})
                assert isinstance(headers, dict)
                self.source_requests.append(
                    {
                        "url": url,
                        "method": request.get("method"),
                        "postData": request.get("postData", ""),
                        "interceptedMonotonicMs": time.monotonic() * 1000,
                        "hasViewScope": any(
                            str(name).lower() == "x-rozt-view" and bool(value)
                            for name, value in headers.items()
                        ),
                    }
                )
        elif method == "Network.responseReceived":
            assert isinstance(params, dict)
            response = params.get("response", {})
            assert isinstance(response, dict)
            url = str(response.get("url", ""))
            if "/v1/" in url:
                self.api_responses.append(
                    {
                        "url": url,
                        "status": response.get("status"),
                        "atMs": (time.monotonic() - self.started_at) * 1000,
                    }
                )
        elif method == "Fetch.requestPaused":
            assert isinstance(params, dict)
            request_id = str(params["requestId"])
            request = params.get("request", {})
            assert isinstance(request, dict)
            url = str(request.get("url", ""))
            if is_source_chunk_url(url):
                headers = request.get("headers", {})
                assert isinstance(headers, dict)
                recorded = {
                    "url": url,
                    "method": request.get("method"),
                    "postData": request.get("postData", ""),
                    "interceptedMonotonicMs": time.monotonic() * 1000,
                    # Do not write the server-issued token into reports. Its presence is the
                    # useful authority diagnostic; the credential itself is not.
                    "hasViewScope": any(
                        str(name).lower() == "x-rozt-view" and bool(value)
                        for name, value in headers.items()
                    ),
                }
                if self.failed_request is None:
                    # Network.requestWillBeSent precedes the Fetch pause and remains enabled after
                    # interception is removed, so it observes retries without perturbing them.
                    self.failed_request = next(
                        (
                            candidate
                            for candidate in reversed(self.source_requests)
                            if candidate.get("url") == recorded["url"]
                            and candidate.get("postData") == recorded["postData"]
                        ),
                        recorded,
                    )
                    if self.fault_mode == "reset":
                        self.send(
                            "Fetch.failRequest",
                            {"requestId": request_id, "errorReason": "ConnectionReset"},
                        )
                    elif self.fault_mode == "http-503":
                        problem = b'{"code":"temporarilyUnavailable","message":"injected browser regression fault"}'
                        self.send(
                            "Fetch.fulfillRequest",
                            {
                                "requestId": request_id,
                                "responseCode": 503,
                                "responseHeaders": [
                                    {
                                        "name": "Content-Type",
                                        "value": "application/problem+json",
                                    }
                                ],
                                "body": base64.b64encode(problem).decode("ascii"),
                            },
                        )
                    else:
                        raise RuntimeError(f"unexpected intercepted fault mode {self.fault_mode}")
                    # Continuing every retry through Fetch interception can itself keep Chrome's
                    # reset connection in the poisoned pool.  CDP preserves command order: fail
                    # exactly the first request, then stop intercepting while Network keeps
                    # observing the semantic retry.
                    if not self.hold_retry_after_fault:
                        self.send("Fetch.disable")
                        self.fetch_interception_disabled = True
                    return
                if self.hold_retry_after_fault and self.held_retry_request_id is None:
                    self.held_retry_request = recorded
                    self.held_retry_request_id = request_id
                    return
            self.send("Fetch.continueRequest", {"requestId": request_id})
        elif method in ("Runtime.exceptionThrown", "Log.entryAdded"):
            self.console_errors.append(json.dumps(params, sort_keys=True))

    def release_held_retry(self) -> bool:
        request_id = self.held_retry_request_id
        if request_id is None:
            return False
        self.send("Fetch.continueRequest", {"requestId": request_id})
        self.send("Fetch.disable")
        self.fetch_interception_disabled = True
        self.held_retry_request_id = None
        return True


OBSERVER_SOURCE = r"""
(() => {
  const state = globalThis.__roztFetchRegression = {
    statuses: [], errors: [], startedAt: performance.now()
  };
  const capture = () => {
    for (const node of document.querySelectorAll('.raw-plane-status')) {
      const text = (node.textContent || '').trim();
      if (text && state.statuses.at(-1)?.text !== text) {
        state.statuses.push({text, atMs: performance.now() - state.startedAt});
      }
    }
  };
  const observer = new MutationObserver(capture);
  observer.observe(document, {subtree: true, childList: true, characterData: true});
  window.addEventListener('error', event => state.errors.push(String(event.message || event.error)));
  window.addEventListener('unhandledrejection', event => state.errors.push(String(event.reason)));
  document.addEventListener('DOMContentLoaded', capture);
})();
"""


WAIT_SOURCE = r"""
new Promise(resolve => {
  const deadline = performance.now() + TIMEOUT_MS;
  const inspect = () => {
    const state = globalThis.__roztFetchRegression || {statuses: [], errors: []};
    const canvases = [...document.querySelectorAll('.plane-workspace-canvas')];
    const anchors = [...document.querySelectorAll('.raw-plane-anchor')];
    const statuses = [...document.querySelectorAll('.raw-plane-status')];
    const terminal = statuses.find(node => node.classList.contains('raw-plane-error'));
    const initialLoadObserved = state.statuses.length > 0;
    // One workspace compositor owns every 2D pane. A request is settled when that canvas has
    // drawable storage, at least one typed pane anchor is registered, and no plane status remains.
    // The source-request assertion below prevents an unrelated workspace canvas from passing.
    const complete = initialLoadObserved && canvases.length >= 1 && anchors.length >= 1 &&
      canvases.every(canvas => canvas.width > 0 && canvas.height > 0) &&
      statuses.length === 0;
    if (terminal || complete || performance.now() >= deadline) {
      resolve({
        complete,
        timedOut: !terminal && !complete,
        terminal: terminal ? (terminal.textContent || '').trim() : null,
        canvasCount: canvases.length,
        anchorCount: anchors.length,
        canvasSizes: canvases.map(canvas => [canvas.width, canvas.height]),
        canvasRects: canvases.map(canvas => {
          const rect = canvas.getBoundingClientRect();
          return [rect.x, rect.y, rect.width, rect.height];
        }),
        anchorRects: anchors.map(anchor => {
          const rect = anchor.getBoundingClientRect();
          return [rect.x, rect.y, rect.width, rect.height];
        }),
        viewport: [innerWidth, innerHeight, devicePixelRatio],
        visibleStatuses: statuses.map(node => (node.textContent || '').trim()),
        recordedStatuses: state.statuses,
        windowErrors: state.errors,
        bodyText: (document.body?.innerText || '').slice(0, 12000),
      });
      return;
    }
    requestAnimationFrame(inspect);
  };
  inspect();
})
"""


@contextlib.contextmanager
def chromium_case(
    executable: str,
    fault_mode: str = "none",
    *,
    extra_args: tuple[str, ...] = (),
):
    with tempfile.TemporaryDirectory(
        prefix="rozt-browser-regression-", ignore_cleanup_errors=True
    ) as profile, tempfile.TemporaryFile(mode="w+") as stderr_log:
        process = subprocess.Popen(
            [
                executable,
                "--headless=new",
                "--no-sandbox",
                "--disable-dev-shm-usage",
                "--remote-debugging-port=0",
                f"--user-data-dir={profile}",
                "--no-first-run",
                "--no-default-browser-check",
                *extra_args,
                "about:blank",
            ],
            stdout=subprocess.DEVNULL,
            stderr=stderr_log,
            text=True,
        )
        try:
            active_port = pathlib.Path(profile) / "DevToolsActivePort"
            deadline = time.monotonic() + 15
            while not active_port.exists() and process.poll() is None:
                if time.monotonic() >= deadline:
                    raise RuntimeError("Chromium did not publish its DevTools port")
                time.sleep(0.02)
            if process.poll() is not None:
                stderr_log.seek(0)
                stderr = stderr_log.read()
                raise RuntimeError(f"Chromium exited during startup: {stderr[-2000:]}")
            port = active_port.read_text().splitlines()[0]
            target = read_json(f"http://127.0.0.1:{port}/json/new?about:blank", method="PUT")
            assert isinstance(target, dict)
            client = DevTools(str(target["webSocketDebuggerUrl"]), fault_mode)
            try:
                yield client
            finally:
                client.close()
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


def run_case(
    executable: str, origin: str, dataset: str, timeout_seconds: float, fault_mode: str
) -> dict[str, object]:
    with chromium_case(executable, fault_mode) as client:
        # Runtime.evaluate below owns the event-driven deadline. Keep the CDP socket
        # slightly longer so a legitimately slow first catalog/dataset open is not
        # misreported as a transport failure by websocket-client's default timeout.
        client.socket.settimeout(timeout_seconds + 15)
        client.command("Page.enable")
        client.command("Network.enable")
        client.command("Runtime.enable")
        client.command("Log.enable")
        client.command(
            "Page.addScriptToEvaluateOnNewDocument", {"source": OBSERVER_SOURCE}
        )
        if fault_mode != "none":
            client.command(
                "Fetch.enable",
                {
                    "patterns": [
                        {
                            "urlPattern": SOURCE_CHUNK_URL_PATTERN,
                            "requestStage": "Request",
                        }
                    ]
                },
            )
        url = f"{origin}/?dataset={urllib.parse.quote(dataset)}"
        client.command("Page.navigate", {"url": url})
        expression = WAIT_SOURCE.replace("TIMEOUT_MS", str(int(timeout_seconds * 1000)))
        result = client.command(
            "Runtime.evaluate",
            {
                "expression": expression,
                "awaitPromise": True,
                "returnByValue": True,
                "userGesture": True,
            },
        )
        remote = result.get("result", {})
        assert isinstance(remote, dict)
        outcome = remote.get("value", {})
        assert isinstance(outcome, dict)
        outcome["dataset"] = dataset
        outcome["faultMode"] = fault_mode
        outcome["failedRequest"] = client.failed_request
        outcome["sourceRequestCount"] = len(client.source_requests)
        outcome["apiRequests"] = client.api_requests
        outcome["apiResponses"] = client.api_responses
        outcome["consoleErrors"] = client.console_errors
        failed = client.failed_request
        outcome["failedRequestRetried"] = bool(
            failed
            and sum(
                request.get("url") == failed.get("url")
                and request.get("postData") == failed.get("postData")
                for request in client.source_requests
            )
            >= 2
        )
        if failed:
            body = source_chunk_request(failed)
            retry_status = next(
                (
                    status
                    for status in outcome.get("recordedStatuses", [])
                    if isinstance(status, dict)
                    and "retrying" in str(status.get("text", "")).lower()
                ),
                None,
            )
            outcome["failureDiagnostic"] = {
                "route": failed.get("url"),
                "typedClass": (
                    "retryable-browser-transport/connection-reset"
                    if fault_mode == "reset"
                    else "retryable-http-status/503"
                ),
                "viewScopeBound": failed.get("hasViewScope"),
                "source": body.get("source"),
                "layerId": body.get("layerId"),
                "level": body.get("level"),
                "sourceIndex": body.get("sourceIndex"),
                "chunks": body.get("chunks"),
                "requestGeneration": body.get("batchGeneration"),
                "retryingAtMsAfterNavigation": (
                    retry_status.get("atMs") if retry_status else None
                ),
            }
        return outcome


def validate(outcome: dict[str, object]) -> list[str]:
    problems = []
    injected = outcome.get("faultMode", "http-503") != "none"
    if not outcome.get("sourceRequestCount"):
        problems.append("no source-chunk request was observed")
    if injected and not outcome.get("failedRequest"):
        problems.append("no source-chunk request was intercepted")
    if injected and not outcome.get("failedRequestRetried"):
        problems.append("the failed semantic request was not retried")
    if not outcome.get("complete"):
        problems.append(
            f"requested raw planes did not settle: {outcome.get('terminal') or outcome.get('visibleStatuses')}"
        )
    statuses = outcome.get("recordedStatuses", [])
    status_text = "\n".join(
        str(item.get("text", "")) for item in statuses if isinstance(item, dict)
    )
    searchable = "\n".join(
        (
            status_text,
            str(outcome.get("bodyText", "")),
            *map(str, outcome.get("windowErrors", [])),
            *map(str, outcome.get("consoleErrors", [])),
        )
    ).lower()
    if injected and "retrying" not in status_text.lower():
        problems.append("the temporary retrying state was not observed")
    if FORBIDDEN_SECONDARY_ERROR in searchable:
        problems.append("the secondary shared-fetch failure escaped into the browser UI")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", default="http://127.0.0.1:9876")
    parser.add_argument("--dataset", action="append", dest="datasets")
    parser.add_argument("--chromium")
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument(
        "--fault",
        action="append",
        choices=("none", "http-503", "reset"),
        dest="fault_modes",
        help="fault mode(s); defaults to a clean baseline followed by one transient HTTP fault",
    )
    parser.add_argument("--report")
    arguments = parser.parse_args()
    executable = chromium_executable(arguments.chromium)
    origin = arguments.origin.rstrip("/")
    datasets = arguments.datasets or list(DEFAULT_DATASETS)
    fault_modes = arguments.fault_modes or ["none", "http-503"]
    reports = []
    failed = False
    for dataset in datasets:
        for fault_mode in fault_modes:
            outcome = run_case(executable, origin, dataset, arguments.timeout, fault_mode)
            outcome["problems"] = validate(outcome)
            reports.append(outcome)
            failed |= bool(outcome["problems"])
            print(
                f"{dataset} [{fault_mode}]: {'FAIL' if outcome['problems'] else 'PASS'}; "
                f"{outcome.get('sourceRequestCount')} source requests; "
                f"statuses={outcome.get('recordedStatuses')}",
                flush=True,
            )
    document = {"origin": origin, "chromium": executable, "cases": reports}
    if arguments.report:
        pathlib.Path(arguments.report).write_text(
            json.dumps(document, indent=2, sort_keys=True) + "\n"
        )
    if failed:
        print(json.dumps(document, indent=2, sort_keys=True))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
