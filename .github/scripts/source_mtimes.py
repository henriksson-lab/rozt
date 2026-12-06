#!/usr/bin/env python3
"""Source-file modification times for cached Rust builds in CI.

Cargo decides whether a path crate (a workspace member or a sibling checkout) is up to date by
comparing the modification times of its sources against those of its build outputs. A fresh
checkout gives every file the current time, so restored build outputs of local crates are always
considered stale and every local crate is rebuilt.

This script keeps a manifest of the Git blob ids of every tracked file next to the build cache:

  apply MANIFEST REPO...  Files whose blob id equals the one in the manifest (the sources the
                          cached outputs were built from) get an old fixed modification time, so
                          Cargo reuses their outputs. Changed and new files keep the checkout time
                          and their crates are rebuilt. Directories whose tracked entries are
                          unchanged get the old time as well. Without a manifest nothing changes.
  save MANIFEST REPO...   Writes the manifest of the current checkout. Run only after a
                          successful build, so the manifest always matches the cached outputs.

REPO paths are relative to the current directory and are stored with forward slashes.
"""

import json
import os
import subprocess
import sys

# 2000-01-01T00:00:00Z: older than any build output.
OLD_TIME = 946684800


def tracked_files(repos):
    files = {}
    for repo in repos:
        out = subprocess.run(
            ["git", "-C", repo, "ls-files", "-s", "-z"], capture_output=True, check=True
        ).stdout
        for record in out.split(b"\0"):
            if not record:
                continue
            meta, path = record.split(b"\t", 1)
            mode, blob, _stage = meta.split()
            if mode == b"160000":  # gitlink: a nested repository, listed on its own
                continue
            name = repo.rstrip("/") + "/" + path.decode("utf-8", "surrogateescape")
            files[name] = mode.decode() + ":" + blob.decode()
        # Files edited after checkout differ from their index entry: never treat them as cached.
        dirty = subprocess.run(
            ["git", "-C", repo, "diff", "--name-only", "-z"], capture_output=True, check=True
        ).stdout
        for path in dirty.split(b"\0"):
            if path:
                files[repo.rstrip("/") + "/" + path.decode("utf-8", "surrogateescape")] = "dirty"
    return files


def directory_entries(files):
    entries = {}
    for name in files:
        parts = name.split("/")
        for i in range(1, len(parts)):
            entries.setdefault("/".join(parts[:i]), set()).add(parts[i])
    return entries


def set_old_time(path):
    try:
        os.utime(path, (OLD_TIME, OLD_TIME), follow_symlinks=False)
    except NotImplementedError:  # Windows: no lutimes
        if not os.path.islink(path):
            os.utime(path, (OLD_TIME, OLD_TIME))


def apply(manifest_path, repos):
    if not os.path.exists(manifest_path):
        print(f"no source manifest at {manifest_path}: all sources keep the checkout time")
        return
    with open(manifest_path, encoding="utf-8") as f:
        previous = json.load(f)
    current = tracked_files(repos)
    unchanged = [name for name, blob in current.items() if previous.get(name) == blob]
    for name in unchanged:
        set_old_time(name)
    old_dirs = directory_entries(previous)
    kept_dirs = [d for d, e in directory_entries(current).items() if old_dirs.get(d) == e]
    # Deepest first, so setting a parent's time is not undone by touching a child.
    for d in sorted(kept_dirs, key=lambda d: -d.count("/")):
        set_old_time(d)
    changed = sorted(name for name in current if previous.get(name) != current[name])
    print(
        f"{len(unchanged)} of {len(current)} tracked files unchanged since the cached build "
        f"({len(kept_dirs)} directories); {len(changed)} changed or new"
    )
    for name in changed[:40]:
        print(f"  changed: {name}")
    if len(changed) > 40:
        print(f"  ... and {len(changed) - 40} more")


def save(manifest_path, repos):
    current = tracked_files(repos)
    os.makedirs(os.path.dirname(os.path.abspath(manifest_path)), exist_ok=True)
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump(current, f, sort_keys=True, separators=(",", ":"))
    print(f"wrote {len(current)} entries to {manifest_path}")


def main():
    if len(sys.argv) < 4 or sys.argv[1] not in ("apply", "save"):
        sys.exit(__doc__)
    command, manifest_path, repos = sys.argv[1], sys.argv[2], sys.argv[3:]
    (apply if command == "apply" else save)(manifest_path, repos)


if __name__ == "__main__":
    main()
