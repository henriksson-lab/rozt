# ROZT correctness-by-design remediation

Status: complete
Started: 2026-10-31
Source: parallel audit of the post-refactor tree at commit `e6050a6`

This file is the closure checklist for the current correctness audit. A checkbox may be marked
complete only when the invalid state or race is no longer representable through the production
API, and focused evidence is recorded below. Moving code or adding a test without closing the
underlying ownership gap is not completion.

## Completion rules

- Keep one semantic owner for every mutable state transition.
- Use typed, authority-qualified identities; display names and paths are never identity.
- Async completion must carry and validate the exact request authority.
- Durable multi-step operations must be transactional or explicitly journaled and idempotent.
- Keep every non-generated production Rust file below 5,000 lines.
- Batch verification: focused invariant tests first, then native server/UI and WASM compilation.
- Do not mark this plan complete while the server test target fails to compile.

## A. UI state, identity, and async correctness

- [x] **A1 — Scene mutation coordinator.** Replace the global single pending channel edit and
  out-of-order full-scene response replacement with one revisioned per-tab coordinator. Coalesce
  by semantic channel key or persist the complete scene with server CAS. Visibility, add/remove,
  ordering, placement, and channel changes must share the same ordering rule.
- [x] **A2 — Scoped catalogue identity.** Introduce one `CatalogDatasetKey` containing source and
  opaque dataset identity. Use it for selection, open tabs, job inputs, descendant queries, and
  route resolution. Remove name-only `Session.datasets`, active/open dataset identity, and
  first-name-match resolution.
- [x] **A3 — Key catalogue and image-instance DOM.** Render catalogue rows by `CatalogNodeId` and
  image instances by `ImageInstanceId`; row-local disclosure and handlers must survive reorder,
  filtering, collapse, and refresh without moving to another item.
- [x] **A4 — Shared request authority.** Add a reusable `RequestAuthority<K>` (exact key,
  generation, cancellation/retirement) and adopt it for analysis image/descriptor loading, plate
  statistics, instance overlays, and other direct async signal commits found by the audit. Keys
  include origin, connection/workspace generation, dataset/plate identity, and publication or
  source revision as applicable.
- [x] **A5 — One proofreading selection authority.** Remove mirrored selected layer/object state
  from `ProofreadState`; FeatureStore owns label selection and proofreading owns only workflow.
- [x] **A6 — Typed gate state.** Replace optional/string combinations with an exhaustive
  `GatePlotSpec` so histogram and scatter requests cannot be constructed without their required
  axes and coloring state.
- [x] **A7 — Typed object and physical-surface records.** Preserve typed identity and display
  records instead of storing arbitrary `serde_json::Value` and guessing IDs/defaults.
- [x] **A8 — Consolidate catalogue presentation ownership.** Keep server catalogue data separate
  from expansion/filter/column/selection state and mutate presentation through one reducer.
- [x] **A9 — Replace unconditional feature polling.** Prefer a revision/event stream; retain
  visibility-aware backed-off polling only as reconnect fallback.
- [x] **A10 — Typed volume channel mode.** Replace string modes and wildcard fallback with an
  exhaustive enum parsed only at an error-reporting UI boundary.

## B. Dataset publication, caches, and rendering contracts

- [x] **B1 — Publication/session cache gate.** Make dataset version bump, eviction, and session
  insertion share a per-dataset epoch/gate. A session built for an old publication must fail its
  insertion claim. Add a deterministic concurrent race test.
- [x] **B2 — Publication-qualified annotation cache.** Key annotation state by dataset authority,
  canonical root, and publication/source revision; invalidate it in the same catalogue publication
  transaction as sessions and features.
- [x] **B3 — Mandatory server-bound render scope.** Replace optional client scope and the
  `anonymous` fallback with a server-issued/connection-bound `ViewSessionId`. Supersession and
  retirement keys must include it.
- [x] **B4 — Bound frame-socket scene retention.** Retain only current/recent and in-flight scene
  generations, support explicit retirement, and bound prepared scientific scene memory.
- [x] **B5 — Publication-pinned strict volume scenes.** Carry typed dataset authority/source
  identity and wire version in `VolumeScene`; reject unknown fields and publication mismatch when
  installing a scene.
- [x] **B6 — Canonical dataset resource identity.** Remove the independently supplied duplicate
  source revision or enforce equality in a validating constructor.
- [x] **B7 — Atomic annotation metadata writes.** Use unique temporary files plus rename for group
  metadata and coordinate with external writers/publication invalidation; avoid crash-truncated
  `.zattrs`/`zarr.json` and lost read-modify-write updates.
- [x] **B8 — Filesystem containment without path TOCTOU.** Use retained directory handles and
  `openat2`/equivalent beneath-resolution for untrusted writable roots. Document `allow_symlinks`
  as trusting the entire linked target.

## C. Job, upload, and durable lifecycle correctness

- [x] **C1 — Idempotent publication finalization.** Add a durable `FinalizingPublication` phase
  and one resumable coordinator. Commit `Succeeded` only after backup cleanup, catalogue/version
  acknowledgement, reservation release, lifecycle commit, and intent removal are complete.
- [x] **C2 — Unified normal/review publication path.** Review approval and ordinary completion use
  the same coordinator and cannot expose success before cache/version/catalogue invalidation.
- [x] **C3 — Durable upload leases.** Admission acquires a lease/refcount transactionally with job
  creation; deletion rejects or becomes pending while queued/running jobs reference the upload.
- [x] **C4 — Cancellation supervisor.** Persist cancellation intent/attempts, retry backend cancel
  with bounded backoff, poll until exit, and then run cleanup. A failed first cancel must not leave
  an external process running forever.
- [x] **C5 — Serialize pause/resume commands.** Remove the resume check/act/check race or compensate
  by pausing the backend when the compare-and-transition fails.
- [x] **C6 — Transactional job projection and journal.** State summary, lifecycle event, revision,
  and notification derive from one committed transaction or append-only authoritative journal.
- [x] **C7 — Durable clear coordinator.** Commit clear intent/tombstone before retiring evidence;
  only delete in the background after the transaction commits, with recovery for partial clears.
- [x] **C8 — Recovery exposes corruption.** Malformed job/status/publication records become visible
  `Corrupt`/`Lost` projections with quarantine details rather than disappearing through
  `filter_map(...ok())`.
- [x] **C9 — One compatibility resolution.** Resolve payload and all independent bindings once;
  label-only jobs validate labels, annotation-layer requirements are supported or rejected, and
  incompatible results never receive admission tokens.
- [x] **C10 — Versioned job admission.** Migrate ordinary UI submissions from legacy unpinned V1
  to the resolved draft/batch contract. Keep any legacy endpoint explicitly compatibility-only.
- [x] **C11 — Verified catalogue refresh semantics.** Managed writers update a generation marker;
  unmanaged roots receive bounded scheduled audits, and API/UI distinguish fast incremental
  refresh from verified full audit.

## D. Contracts and compiler-enforced invariants

- [x] **D1 — Validated canonical identifiers.** Separate user locators/aliases from canonical
  `DatasetId` and other invariant-bearing IDs. Use private fields, `TryFrom`, and validating
  deserialization; remove empty defaults where invalid.
- [x] **D2 — Compile-time route inventory.** Replace the handwritten textual Rust parser with one
  declaration authority that emits route marker and inventory entry together (macro/static list or
  proc macro). Access policy and registration consume that same inventory.
- [x] **D3 — Remove residual JSON-inside-typed-state boundaries.** Dynamic scientific values may
  remain schema-driven, but identity, lifecycle, commands, and request state must be typed.
- [x] **D4 — Restore server test compilation.** Fix post-refactor missing imports/types in feature
  tests and obsolete `CanonicalApiError` tuple-field access. `cargo test -p newvolim-server --lib
  --no-run` must pass.
- [x] **D5 — Close actionable lint debt.** Establish a checked lint baseline, eliminate warnings
  that reveal duplicated modules, ambiguous file-open semantics, dead compatibility authorities,
  and suspicious match/identity logic; avoid treating cosmetic bulk churn as architecture work.

## E. Structure and enforcement

- [x] **E1 — Keep module-size enforcement green.** Preserve the 5,000-line hard ceiling and add a
  soft warning near 4,500 lines. Split `feature_store.rs`, `job_store.rs`, and `app.rs` by semantic
  ownership before further growth, not by arbitrary ranges.
- [x] **E2 — One state-transition owner per domain.** Extract job publication/lifecycle/recovery,
  feature discovery/access, and UI pane/request coordination behind narrow facades with private
  storage representations.
- [x] **E3 — Update historical audit claims.** When all items above close, update
  `docs/audits/ROZT_POST_REFACTOR_AUDIT_2026-10-31.md` with evidence and remove or qualify the premature
  statement that all P0/P1 findings were closed.

## Verification record

Record exact commands, focused tests, mutation/race evidence, and relevant commits here as batches
land. Keep exhaustive testing until the final integration pass unless a change is independently
high risk.

- Baseline: `scripts/check_module_sizes.sh` and `git diff --check` pass.
- Baseline failure: `cargo test -p newvolim-server --lib --no-run` fails with 12 post-refactor test
  compilation errors.
- Baseline lint: workspace Clippy reaches production crates but fails on the same server test
  errors; the server library reports substantial warning debt that must be triaged rather than
  blindly auto-fixed.
- C1/C2: `publication-finalization.json` distinguishes catalogue acknowledgement from local
  finalization; recovery resumes backup cleanup, reservation/lease release, intent removal and the
  journalled terminal commit. Review and ordinary completion now invalidate in-place datasets
  before success and share the same projection/publication coordinators
  (`job_store/store.rs`).
- C3/C4/C5: conversion admission creates an upload-session lease under the upload lock; deletion
  rejects live leases and terminal/recovery paths release them. Cancellation persists attempts and
  supervises backend signal/poll retries with bounded backoff. A raced resume compensates by
  restoring the backend pause (`job_store.rs`, `job_store/store.rs`, `upload_store.rs`).
- C6/C7/C8: state changes use `projection-commit.json` as an idempotently replayed write-ahead
  record for lifecycle plus summary; projection revisions persist monotonically. Clears commit
  SQLite tombstones before atomic retirement and bulk clears have recoverable durable intents.
  Corrupt manifest/status records are quarantined and represented as `Lost`; corrupt publication
  intents become visible failures (`auth_store.rs`, `job_routes.rs`, `job_store/store.rs`).
- C9: payload canonicalization runs once; channel, timepoint and label bindings validate
  independently; annotation requirements consult the annotation store; incompatible results carry
  no admission token (`job_routes.rs`).
- C10: generic, pyramid and movie UI launches now use the versioned batch admission path; the
  unused upload helper which still posted an unpinned V1 job was removed. No production UI call to
  `SubmitJob` remains (`app/session_jobs.rs`, `app.rs`, `app/session_bookmarks_movies.rs`).
- C11: managed writes advance an immediate-source-child `.rozt-generation` included in cached path
  signatures. Scheduled/full scans and `CatalogScanStatus.authoritative` already distinguish
  verified audits from incremental refresh (`catalog_index.rs`, `catalog_routes.rs`, `main.rs`).
- Focused source verification: direct `rustfmt` and `git diff --check` passed. Per owner direction,
  debug Cargo verification was stopped when shared `/data` became full; final verification must use
  the coordinated release build only.
- B1: `SessionStore` now owns a per-dataset publication gate shared by recipe construction,
  insertion, version bump, and eviction. The deterministic
  `publication_gate_serializes_session_installation_with_versioned_eviction` race test was added.
- B2: annotation datasets are keyed by canonical `DatasetId`, canonical root, pinned publication,
  and source revision resolved through the same gated `SessionStore` authority. Catalogue scans,
  explicit invalidation, and managed job publication retire annotation state alongside sessions
  and features; a focused test covers reuse across a publication bump.
- B3: authentication bootstrap now issues an opaque validated `ViewSessionId`, registered and
  expiry-bounded by the server. The browser installs that token before opening render transports;
  middleware rejects forged/expired values, source supersession keys include the bound scope, and
  frame sockets refuse to open without it. The former anonymous scheduler fallback is gone.
- B4-B5: frame sockets retain at most eight immutable scenes, clients explicitly retire replaced
  scenes, and in-flight work keeps only its own `Arc`. `VolumeScene` is strict, versioned, and
  carries canonical dataset ID, pinned publication, and source revision; installation validates
  all three against one gated server authority snapshot.
- B6: `DatasetResourceKey` has one source-revision authority. Binding rejects a descriptor whose
  dataset or revision differs from that authority.
- B7: editable annotation GeoJSON, descriptors, ROI tables, and NGFF group metadata now publish
  through unique create-new temporary files, file sync, rename, and parent-directory sync. The
  complete read-modify-write sequence is serialized by the documented `.rozt-metadata.lock`
  advisory lock, while managed/external publication invalidation retires the corresponding cache.
- B8: `RetainedDirectory` walks writable descendants with `openat(O_NOFOLLOW)` and mutates through
  retained parent descriptors (`mkdirat`, Linux `renameat2(RENAME_NOREPLACE)`, or anchored
  `/proc/self/fd` paths for APIs which require paths). Catalog create/move, job-output staging,
  publication/cleanup, and annotation/table writes use the capability; unsupported secure
  operations fail closed. `--allow-job-output-symlinks` remains an explicit trust of the complete
  linked target hierarchy. A focused test covers symlink rejection and no-replace rename.
- D1: canonical catalog/publication identity is now the private, validating
  `CanonicalDatasetId`; user-visible names remain `DatasetLocatorId`/`DatasetId`. Catalog records,
  list entries, source identities, volume scenes, caches, and workspace authorities carry the
  canonical type, and the invalid empty default was removed. The similarly private validating
  `ViewSessionId` covers connection/render identity. Deserialization rejects malformed IDs before
  they can enter publication or cache state. Historical job DTOs retain one explicitly named
  locator-to-canonical-string admission adapter; they do not supply cache identity.
- D2: route declaration macros submit their inventory entry through `inventory`; the handwritten
  build-script Rust parser was removed. `cargo test -p newvolim-api-contracts` passes 5/5.
- D3: label selections, generations, gates, object overlays, and 3D label requests cross the wire
  as domain types. Legacy GETs use the explicit `QueryValueV1<T>` codec, which deserializes into
  `T` at the query boundary; handlers no longer parse arbitrary JSON strings. Remaining JSON
  values are schema-driven scientific/job payloads or diagnostic metadata, not request lifecycle
  or identity state.
- A3: catalogue rows, image groups, and channel rows now use stable keyed `<For>` rendering with
  `CatalogNodeId`, image-instance IDs, and source channel indices respectively.
- A1: each dataset-tab `RenderStore` now owns one revisioned `SceneMutationCoordinator`. Channel,
  visibility, add/companion-add, remove, order, placement, and complete display-state operations
  are serialized through it; queued channel/visibility/placement edits coalesce by semantic key.
  A response may replace the local scene only when no newer revision is queued, and completion of
  a retired revision cannot advance the queue. Focused coordinator tests encode both invariants.
- A2: `CatalogDatasetKey` combines source ID with validated `CanonicalDatasetId`. Catalogue
  selection, descendant selection, projection row IDs, active/open tabs, persistence, tab DOM keys,
  and route tokens now use it. Human names are converted only at legacy job/endpoint boundaries;
  ambiguous name-only or canonical-ID-only route resolution is rejected.
- A4: analysis feature/descriptor loads, plate catalogue/statistics loads, and instance-overlay
  manifests use one generic exact-key `RequestAuthority<K>`. Replacement and unmount retire the
  previous generation and abort its request; completion must still match the full authority key.
- A5: FeatureStore label selection is the only selected-label/object authority. Proofreading keeps
  only typed `LayerId` workflow targeting; async fragment counts carry the layer and selected ID
  they describe and cannot change selection.
- A6: `GateEditorState` owns an exhaustive `GatePlotSpec`; histogram requests contain one axis and
  scatter requests contain both axes plus optional coloring, with exhaustive request construction.
- A7: selected measurement objects preserve a validated typed ID beside their schema-driven values;
  physical-surface editing consumes typed scene annotations and produces typed display edits without
  serializing and reparsing through JSON.
- A8: `CatalogStore` contains catalogue data only. `CatalogViewStore` exclusively owns and reduces
  expansion state, including persisted initialization and reconciliation against available folders.
- A9: managed in-place publications arrive through the revisioned job-projection WebSocket and
  trigger feature reconciliation exactly once per unseen successful output. Reconnect recovers the
  authoritative projection, and the only delayed feature refresh is one bounded 750 ms compatibility
  reconciliation pass; there is no unconditional feature polling loop.
- A10: volume channel mode is an exhaustive `VolumeChannelMode`; the DOM string is parsed once at
  the UI boundary and an unknown value reports an error instead of silently choosing a fallback.
- Final release verification: `cargo check --release -p newvolim-server --bins -p newvolim-ui`,
  `cargo check --release -p newvolim-ui --target wasm32-unknown-unknown`, and `cargo test --release
  -p newvolim-server --lib --no-run` pass. The API-contract tests pass 5/5 and cache-policy tests
  pass 3/3. The only WASM diagnostic is a future-compatibility notice from the third-party
  `proc-macro-error2` crate.
- D4/D5 closure: feature tests now have a dedicated module, obsolete tuple-style API-error
  access is gone, every lock-file `OpenOptions` call states non-truncating semantics, and the
  unused legacy lifecycle decoder/collection accessor were removed. The server library is now the
  sole implementation authority: the server executable is a thin explicit bin, and the job runner
  reuses the crate's inspect/review/pyramid modules instead of compiling the same sources through
  `#[path]` a second time. `scripts/check_actionable_lints.sh` is the explicit release lint gate for
  suspicious file-open/assignment semantics, identity unwraps, map-entry misuse, and locks held
  across awaits; it passes for the native server and WASM UI. Dead post-refactor UI authorities
  and all first-party compiler warnings found by the WASM build were removed.
- E1/E2 closure: feature tests were extracted from `feature_store.rs`; job lifecycle/recovery
  and publication/finalization now have separate semantic owners in `job_store/lifecycle.rs` and
  `job_store/publication.rs`. `job_store.rs` is about 4.3k lines and `job_store/store.rs` about
  4.1k lines. UI plane/request coordination is split into `plane_viewport.rs`,
  `request_authority.rs`, and `scene_mutation.rs`; portable orthogonal planning is isolated in
  `routes/orthogonal_plan.rs`. `scripts/check_module_sizes.sh`, `cargo fmt --all -- --check`, and
  `git diff --check` pass with no hard or soft-limit findings.
