"""Deterministic provenance for frame benchmark reports.

The benchmark client can identify its own source exactly.  A remote server cannot be inferred
from a nearby Git checkout, so callers must either name the deployed build explicitly or point at
the exact executable whose bytes are running.  Reports keep working without that information, but
mark themselves as unsuitable for a durable cross-build comparison.
"""

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import subprocess
from typing import Iterable


def canonical_sha256(value: object) -> str:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        separators=(",", ":"),
        sort_keys=True,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def file_sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def repository_revision(script: pathlib.Path) -> dict[str, object]:
    root = script.resolve().parent.parent
    try:
        revision = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
        dirty = bool(
            subprocess.run(
                ["git", "-C", str(root), "status", "--porcelain", "--untracked-files=no"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout
        )
        return {"revision": revision, "dirty": dirty}
    except (OSError, subprocess.CalledProcessError):
        return {"revision": None, "dirty": None}


def benchmark_provenance(
    *,
    configuration: dict[str, object],
    build_profile: str,
    server_build_id: str | None,
    server_binary: str | None,
    harness_files: Iterable[str],
) -> dict[str, object]:
    paths = [pathlib.Path(path).resolve() for path in harness_files]
    harness_sources = {
        path.name: f"sha256:{file_sha256(path)}"
        for path in sorted(paths, key=lambda path: path.name)
    }
    repository = repository_revision(paths[0])
    binary = pathlib.Path(server_binary).resolve() if server_binary else None
    if binary is not None and not binary.is_file():
        raise ValueError(f"--server-binary is not a file: {binary}")
    binary_digest = f"sha256:{file_sha256(binary)}" if binary is not None else None
    explicit_build = server_build_id or os.environ.get("ROZT_BUILD_ID")
    build = {
        "profile": build_profile,
        "id": explicit_build,
        "binarySha256": binary_digest,
        "binaryPath": str(binary) if binary is not None else None,
    }
    exact_server = bool(build_profile and (explicit_build or binary_digest))
    return {
        "schemaVersion": 1,
        "configurationId": f"sha256:{canonical_sha256(configuration)}",
        "configuration": configuration,
        "serverBuild": build,
        "harness": {
            **repository,
            "sources": harness_sources,
        },
        "durableComparison": exact_server,
        "missingForDurableComparison": []
        if exact_server
        else ["server build ID or executable SHA-256"],
    }
