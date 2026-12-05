# Incremental dataset catalog

ROZT treats the filesystem as authoritative, but it no longer has to rediscover and reopen every
dataset before it can serve the file browser. The catalog is a rebuildable acceleration index,
not a second source of truth.

## Data model

`catalog.sqlite3` lives in the configured state directory. It stores three kinds of records:

- signed discovery results for each immediate child of a configured source;
- signed, parsed image metadata for each image root;
- one complete published catalog revision containing datasets, overlays, plates, analysis
  collection manifests, browser entries, and image metadata.

A path signature contains file kind, size, modification time, device, and inode. SQLite uses WAL
mode and the complete catalog is replaced in one transaction. On restart, ROZT restores the last
authorized revision immediately and verifies every restored path is still inside an allowed root.
Missing or corrupt state is safe: discovery rebuilds it from disk.

## Scan modes

An incremental rescan stats the configured source and its immediate children. An unchanged child
reuses its cached discovery payload, and unchanged image metadata reuses its parsed payload. The
single traversal discovers images, overlays, plates, and analysis collections together. This
replaces four independent recursive walks and avoids parsing root metadata multiple times.

Directory modification times do not necessarily propagate through all ancestors. Consequently an
external process that changes a deep descendant without touching the immediate source child may
not be visible to an incremental rescan. **Full audit** deliberately ignores discovery signatures,
walks all descendants, and refreshes every metadata record. It is the explicit repair/reconciliation
operation for externally modified trees.

ROZT-owned conversion and processing jobs do not need a global scan. Their publication event names
the exact output path; ROZT discovers that path, merges it into a new revision, and invalidates only
feature state associated with that output. The affected source-child cache is dropped so a later
incremental scan cannot restore an older view.

## Publication and UI behavior

Discovery and metadata work occurs off the async executor. Readers continue to use the preceding
immutable maps while a scan runs; completed maps and the persistent snapshot are published only
after the scan succeeds. A failed scan therefore leaves the usable prior catalog intact.

`GET /v1/datasets/rescan` returns scan state. `POST /v1/datasets/rescan` starts an incremental scan,
and `POST /v1/datasets/rescan?full=true` starts a full audit. Both POST operations return promptly.
Status includes mode, phase, catalog revision, elapsed time, dataset count, and metadata cache/read
counts. The file page keeps its current tree visible and polls status until the new revision is
ready; it exposes separate **Rescan** and **Full audit** actions.

Dataset feature caches are invalidated by changed root, not globally. A no-change rescan therefore
does not discard open label, object, gate, segment-map, or region-graph state.

## Correctness checks

Focused tests cover persistent snapshots across reopen, signature-based metadata and subtree reuse,
recursive image discovery without exposing label descendants, and the distinction between cached
incremental scans and full audits for deep external changes. Release measurements for the Teresa
catalog are recorded below after deployment.

## Teresa measurements

Before this change, a rescan of 1,850 catalog entries took about **12.44 seconds** and left the
request blocked for the full operation. That response contained stale catalog state: a live
read-only parity test against the Teresa root found that both the retained legacy walkers and the
unified walker currently resolve the same **1,141 image paths and 10 overlay roots**.

On the deployed release (2026-10-28):

- the first startup reconciliation populated the new index in **2.013 s**;
- a forced full audit, including reparsing all 1,141 image metadata records, took **1.882 s**;
- two unchanged warm incremental scans took **207 ms** and **182 ms**, reusing all 1,141 metadata
  records and preserving the 1,151-entry authoritative catalog.

Thus the normal unchanged rescan is about **61–68× faster** than the former 12.44 s operation.
POST now returns immediately with scan status, so even the full audit no longer blanks or blocks
the existing browser catalog while it runs.
