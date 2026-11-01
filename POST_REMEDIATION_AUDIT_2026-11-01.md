# Post-remediation parallel audit — 2026-11-01

This is a read-only audit of the tree after the three correctness-remediation rounds recorded in
`ROZT_THREE_ROUND_CORRECTNESS_2026-11-01.md`. Three independent passes covered UI lifecycle,
server durability/security, and rendering/data contracts. These findings are not yet remediated.

## Priority summary

- 1 critical server durability gap.
- 7 high or medium-high correctness/resource gaps.
- 6 medium correctness or lifecycle gaps.
- A structural reorganization is warranted, but small cohesive crates should not be merged merely
  for being small. The main problem is capability ownership inside large flat crates/modules.

## UI lifecycle and data operations

### U1 — Same-origin reconnect does not retire dataset request authority (high)

`WorkspaceRequestIdentity` does not carry the connection epoch. A same-origin reconnect advances
`connection_generation` but retains tab owners and their request identity, so an old authenticated
request can complete into the retained owner after reconnect/logout/login.

Evidence: `newvolim-ui/src/app.rs:1088-1095,1297-1333` and
`newvolim-ui/src/app/session_scene.rs:1017-1059`.

Remedy: one typed `DatasetRequestAuthority` containing connection epoch, workspace, and tab owner;
rotate request scopes on every accepted reconnect and rebootstrap retained tabs.

### U2 — Full-resource refreshes are not latest-only (high)

Feature, annotation, and peer-source manifest refreshes have no owner-scoped request generation.
Concurrent refreshes can complete out of order, replace newer state, or clear a loading indicator
while another refresh is still running. Completed jobs deliberately issue immediate and delayed
feature refreshes, making the race ordinary rather than theoretical.

Evidence: `app/session_measurements.rs:27-248`, `app/session_jobs.rs:221-253`,
`app/session_annotations.rs:15-152`, and `app/instance_annotations.rs:34-64`.

Remedy: a shared `ResourceLifecycle<Key>` with latest-only tokens, token-owned loading state, and
server content/publication revisions.

### U3 — Annotation writes and saved-state clearing are not revision-safe (high)

Independent annotation writes can commit in reverse order. Save captures a layer/target and then
marks the layer clean without proving the local edit generation is the one that was saved. Edits
made during the request can therefore be marked clean while absent from durable data. Several
error callbacks also lack the same owner guard used by successful completion.

Evidence: `app/session_annotations.rs:1169-1310` and the other completion branches in that module.

Remedy: per-layer mutation queue and server revision, local edit generations, snapshot-conditional
dirty clearing, and one guarded success/error completion adapter.

### U4 — Analysis rendering borrows current main-tab resource lifecycle (medium)

Analysis reuses the right rendering primitives, but obtains caches, generation, and a fabricated
tab ID from whichever main dataset tab is current. Strong cache keys appear to prevent wrong
pixels today, but unrelated main-tab activity can reset or evict analysis resources and makes a
future correctness regression likely.

Evidence: `app/analysis_components.rs:1385-1440` and `app/render_store.rs:415-466`.

Remedy: an origin-scoped `DatasetResourcePool` keyed by canonical dataset/publication/revision plus
independent `PaneOwner`s. Main and analysis views consume the same service handle without borrowing
one another's lifecycle.

## Server durability, security, and catalogue

### S1 — Clear audit tombstone precedes durable clear intent (critical)

The routes write SQLite tombstones before `JobStore::clear_completed` creates its `Prepared`
intent. A crash between the two leaves audit state saying a job was cleared while the job remains
visible. The later state machine cannot reconcile an operation for which no intent exists.

Evidence: `newvolim-server/src/job_routes.rs:2625,2662`.

Remedy: one clear coordinator persists `Prepared`, writes tombstones bound to the clear ID, advances
to `Tombstoned`, then retires/purges. Callers must not sequence cross-store steps directly.

### S2 — Nested publication identities can overwrite unrelated catalogue entries (high)

Publication collision proof covers the requested top-level name, but derived nested image/overlay
names are inserted without first proving the complete identity set is collision-free.

Evidence: `newvolim-server/src/catalog_routes.rs:1182,1207`.

Remedy: construct and validate the complete ordered proposed identity map before persistence; the
publication proof names every permitted replacement.

### S3 — Failed cancellation terminalization has no live retry owner (high)

After backend exit, cancellation/reconciliation logs a durable transition error and returns. A
transient filesystem failure can leave the live-process job in `Cancelling` until restart.

Evidence: `newvolim-server/src/job_store/store.rs:4454,4502`.

Remedy: persist `TerminalizationPending` and hand it to a live durable retry coordinator before
supervision ends.

### S4 — Catalogue moves lack a durable cross-filesystem/catalogue transaction (high)

Filesystem renames commit before rescan. Parent directories are not fsynced, and a post-rename
rescan error is returned as though nothing committed, encouraging an unsafe retry.

Evidence: `newvolim-server/src/catalog_routes.rs:552` and the rename helper it calls.

Remedy: journal the full move set, perform confined renames, fsync affected parents, record the disk
commit, then reconcile the catalogue. Post-commit errors become pending-reconciliation outcomes.

### S5 — Anonymous bootstrap can allocate an unreachable view scope (medium)

A new view session is issued before fallible guest/account metadata reads. If SQLite then fails, no
cookie is returned but the scope remains allocated until expiry.

Evidence: `newvolim-server/src/auth_store.rs:761`.

Remedy: perform fallible reads before issuance or use the authenticated-login rollback guard.

### S6 — Non-UTF8 catalogue identity remains lossy/partial (medium)

Some directory entries are skipped and other paths use `to_string_lossy`, allowing distinct byte
names to disappear or collapse despite earlier non-UTF8 work.

Evidence: `newvolim-server/src/catalog_routes.rs:245` and `catalog_discovery.rs:60`.

Remedy: retain an encoded byte identity separate from display text, or explicitly publish a partial
scan error. Lossy text must never be identity.

### S7 — Auth schema migration discards all ALTER errors (medium)

Migration ignores errors intended to tolerate duplicate columns, but this also hides corruption,
I/O failure, and incompatible schemas.

Evidence: `newvolim-server/src/auth_store.rs:207`.

Remedy: inspect `PRAGMA table_info`, migrate transactionally only when required, verify the final
schema, and fail startup on unexpected errors.

## Rendering, transport, and resource admission

### R1 — Binary WebSocket requests bypass the application message cap (high)

The WebSocket contract bounds text messages only. Binary data is buffered and decoded without the
same envelope limit; `SetVolumeScene` owns vectors that can trigger large allocations.

Evidence: `newvolim-server/src/websocket_contract.rs:46-69` and
`newvolim-protocol/src/render_wire.rs:454-465,530-540`.

Remedy: enforce one `max_message_bytes` before either decode path and add semantic collection-count
caps for scene sources and overlays.

### R2 — Superseded render waiters are detached rather than aborted (high)

Replacing a Tokio `JoinHandle` drops/detaches the previous task. Stale presentation is rejected,
but obsolete waiters, leases, and queued refinements remain alive until their old work completes.

Evidence: `newvolim-server/src/render_routes.rs:560-562,739,857-864`.

Remedy: abort the previous waiter before replacement and propagate owner cancellation into queued
work; a bounded already-running GPU pass may finish.

### R3 — Full scene plans are serialized into GET query strings (medium-high)

Scene/source authority and recipes are encoded in URLs. Multi-image/layer scenes can exceed browser
or proxy URI limits before reaching the handler.

Evidence: `newvolim-api-contracts/src/endpoint.rs:1842-1862`,
`newvolim-ui/src/app/session_render.rs:31-67`, and
`newvolim-ui/src/app/raw_plane_components.rs:590-629`.

Remedy: typed POST bodies with a stable request hash/ETag for cache identity.

## Modular capability architecture

The target design and migration sequence are in `MODULAR_CAPABILITY_ARCHITECTURE.md`.

Core rules:

1. Data models, persistence, transactions, caches, and operations live in GUI-independent domain
   services/state machines.
2. Leptos components render snapshots and emit typed commands through narrow handles.
3. Static typed capability registries compose pages, ribbon tabs, panes, tools, job definitions,
   compute backends, dataset sources, renderers, and overlays. Dynamic linking is not required.
4. Cargo features select registry entries and heavy dependencies. Missing persisted capabilities
   remain inspectable as unavailable, never corrupt.
5. Prefer cohesive internal modules over new crates. A crate is justified by dependency isolation,
   cross-target compilation, reuse, or a stable protocol boundary—not merely file size.
6. Shared dataset resources are service-owned and keyed by full authority so several panes can
   reuse caches without sharing GUI lifecycle.

The `rust_refactor` repository now has a transactional `move-module-file` command to support the
mechanical phase safely before semantic ownership changes.
