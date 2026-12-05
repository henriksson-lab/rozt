# ROZT correctness-by-design and reuse audit

Status: architecture audit, 2026-10-30; implementation reconciliation appended 2026-10-31. This
follows the first unification pass recorded in `docs/audits/ROZT_UNIFICATION_AUDIT.md`. Three parallel audits
examined UI ownership, server rendering/data publication, and protocol/jobs/catalog architecture.

## Executive summary

The first cleanup created useful foundations: pure catalog projection, shared main/analysis raw-plane
rendering, generation-keyed render lifecycles, a bounded resource-cache core, typed job markers,
shared protocol DTOs, an explicit render planner, and persisted dataset versions. These should be
preserved.

The remaining correctness risks occur where code can bypass those foundations. Important state is
still published through several locks, asynchronous UI completions still write session-global
signals, job behavior is declared in several string-based match trees, and render executors still
make choices that belong to the planner. Consequently, invalid combinations remain representable.

The next pass should optimize for four properties:

1. **One authoritative identity** for every dataset publication, workspace, request, job attempt,
   render plan, and cached resource.
2. **One atomic commit point** for catalog publication, job/batch admission, dataset mutation, and UI
   state transitions.
3. **One exhaustive declaration** of each job, endpoint, rendered semantic, and NGFF node kind.
4. **One reusable engine per behavior**, with small policy/capability adapters rather than parallel
   implementations.

## P0: correctness risks

### 1. Publication, job success, and the catalog are not one transaction

A separate-output job can rename its output into place and be persisted as `Succeeded` before a
best-effort publication message is processed. Publication errors are not acknowledged back to the
job. Catalog data is then installed through several independent locks, so readers can observe a new
dataset map with old entries, overlays, plates, or revision.

Evidence:

- `crates/newvolim-server/src/job_store.rs:2720-2756`
- `crates/newvolim-server/src/main.rs:622-749`
- `crates/newvolim-server/src/main.rs:2564-2707`
- `crates/newvolim-server/src/main.rs:11498-11521`
- `crates/newvolim-server/src/main.rs:11565`

Target design:

```text
Produced output
  -> durable PublicationIntent in outbox
  -> validate/fingerprint output
  -> construct complete immutable CatalogSnapshot
  -> bump publication versions + invalidate affected resources
  -> atomically install snapshot
  -> acknowledge PublicationId
  -> job Publishing -> Succeeded
```

Use one immutable `CatalogSnapshot` behind `ArcSwap` or one lock. It owns canonical dataset records,
image/feature locators, overlays, list entries, plates, collections, and the catalog revision.
Publication is idempotent by `PublicationId`. A job cannot become `Succeeded` until the matching
publication is acknowledged. Startup recovery drains the same outbox rather than using a separate
best-effort path.

### 2. Dataset identity and invalidation are insufficiently authoritative

Full rescan detects changes primarily from paths. In-place chunk/metadata changes at the same path
can retain old sessions, decoded chunks, and versions. Replacing a dataset under the same name can
also leave scoped sessions alive because cache keys contain `scope + NUL + dataset`, while eviction
compares the whole key or the new path. `session_for` returns an existing session without proving
that its root and source revision still match.

Evidence:

- `crates/newvolim-server/src/main.rs:825-876`
- `crates/newvolim-server/src/main.rs:978-1090`
- `crates/newvolim-server/src/main.rs:11460-11531`
- `crates/newvolim-server/src/main.rs:11674-11682`

Target design:

```rust
DatasetRecord {
    id: DatasetId,                 // opaque and stable
    source_id: CatalogSourceId,
    logical_path: LogicalPath,
    image_locator: DatasetLocator,
    feature_locator: Option<DatasetLocator>,
    publication: PublicationVersion, // nonzero
    fingerprint: PublicationFingerprint,
}
```

Cache/session lookup must require the complete immutable publication identity. Reuse is legal only
when dataset ID, canonical locator, version, and source revision all match. Rescan compares a cheap,
writer-produced publication generation/fingerprint, not merely the path. Arbitrary external writers
must either publish immutable stores or call the invalidation/publication API.

### 3. Dataset-scoped UI replies can mutate the wrong tab

Settings, channel changes, layer visibility, and layer creation capture one dataset URL but commit
their replies into session-global signals after `await`. Switching tabs during the request can apply
dataset A's reply to dataset B. Tab tokens currently protect final snapshot restoration, but several
metadata paths check only the dataset string; closing and reopening the same dataset can accept an
old generation.

Evidence:

- `crates/newvolim-ui/src/app.rs:4840-4955`
- `crates/newvolim-ui/src/app.rs:7205-7400`
- `crates/newvolim-ui/src/app.rs:9999-10040`
- `crates/newvolim-ui/src/app.rs:11935-12180`
- `crates/newvolim-ui/src/tab_workspace.rs:95-150`

Target design:

- Each open tab owns a `DatasetWorkspace`, including navigation, display recipe, layers, selections,
  annotations, and command queues.
- Every command carries `WorkspaceIdentity { token, dataset_id, publication_version }`.
- A completion can commit only through `workspace.apply(identity, event)`, which checks identity and
  the legal state transition atomically.
- Cached tabs retain their own command/lifecycle state. No dataset completion writes root-session
  signals directly.
- Metadata parts have independent `Loading | Ready | Failed` state. A feature failure must not
  discard an otherwise valid camera/LUT restore.

### 4. Analysis and plate requests are not latest-semantic-request wins

Collection changes, axis changes, gates, histograms, metadata, point lookup, and plate opening spawn
unkeyed requests that blindly replace shared signals. A slow completion for A can overwrite B and
can clear B's loading indication.

Evidence:

- `crates/newvolim-ui/src/app.rs:2729-3145`
- `crates/newvolim-ui/src/app.rs:3178-3199`

Target design:

- `AnalysisStore` owns separate lifecycles keyed by a complete semantic query:
  `{ collection, reduction, axes, predicates, color, histogram mode, selected object }`.
- `PlateStore` uses `{ plate_id, field, display_mode, generation }`.
- A result is accepted only when both token and semantic key match. Loading/error state belongs to
  the same lifecycle, so an old request cannot clear a newer status.

### 5. Jobs do not yet have transactional admission or an exhaustive lifecycle

Batch children are submitted sequentially and the batch record is written afterward. A failure in
child N leaves earlier children live without a batch record. Output destinations are preflighted but
not reserved. Job state is assigned from multiple paths rather than through an exhaustive transition
table; cancellation backend failure can strand `Cancelling`, and failed attempts do not reliably
clean their owned artifacts.

Evidence:

- `crates/newvolim-server/src/main.rs:7740-7790`
- `crates/newvolim-server/src/job_store.rs:1231-1296`
- `crates/newvolim-server/src/job_store.rs:1465-1505`
- `crates/newvolim-server/src/job_store.rs:2990-3057`

Target design:

- `BatchAdmissionTransaction` validates all children, reserves every output, persists the batch and
  children atomically, then makes them runnable.
- `JobStateMachine::apply(JobEvent)` is the only state mutation API. Illegal transitions cannot be
  expressed through public setters.
- Model execution, review, publication, cancellation, and cleanup as orthogonal typed substates.
- Cancellation is a durable intent processed idempotently; backend failure is recorded and retried.
- Owned-artifact cleanup runs after every unsuccessful attempt.
- UI capabilities (`can_cancel`, `can_retry`, `can_clear`) are projections produced by the same
  state machine, not re-inferred in the browser.

### 6. Multi-input jobs do not pin or lease every input

The manifest durably pins only one primary dataset/version; additional inputs are bare paths.
Validation is performed before dispatch, but another writer may mutate an input between validation
and use. Two writers can validate the same version concurrently.

Evidence:

- `crates/newvolim-server/src/job_store.rs:287-302`
- `crates/newvolim-server/src/job_store.rs:1269-1296`
- `crates/newvolim-server/src/job_store.rs:1901-1935`
- `crates/newvolim-server/src/main.rs:8310-8468`

Target design:

```rust
PinnedDatasetInput {
    id: DatasetId,
    locator: DatasetLocator,
    publication: PublicationVersion,
    source_revision: SourceRevision,
    access: DatasetAccess, // Read or Write(namespace)
}
```

Every manifest stores all resolved inputs. The scheduler acquires read/write leases in stable ID
order, validates every publication while holding those leases, and only then launches execution.
External publication and invalidation participate in the same lease boundary.

### 7. Mutation/version behavior is inferred from job IDs

Success-time invalidation and publication use hand-maintained job-ID lists separate from input/output
contracts. They already disagree: approving an in-place reviewed SAM result can publish files and
mark success without invoking the dataset-change hook/version bump.

Evidence:

- `crates/newvolim-server/src/job_store.rs:1595-1669`
- `crates/newvolim-server/src/job_store.rs:2640-2756`
- `crates/newvolim-server/src/main.rs:7138-7185`

Target design: every definition owns a typed `MutationContract` describing affected dataset
namespaces, whether publication is in-place or separate, conflict policy, invalidation effects, and
cleanup ownership. The publication transaction executes that contract. No job-ID string list may
decide whether scientific data changed.

## P1: structural reuse that closes bypasses

### 8. The job definition registry remains distributed

`BuiltinJobDefinition` is useful, but payload decoding, UI capabilities, validation, resources,
input/output contracts, additional-input resolution, execution, mutation, artifacts, and cleanup are
still declared across several match trees. `BeadLayerDistance`, for example, has an enum variant but
no typed marker/constructor equivalent to most built-ins.

Evidence:

- `crates/newvolim-protocol/src/job_definition.rs`
- `crates/newvolim-server/src/job_store.rs:810-1055`
- `crates/newvolim-server/src/job_store.rs:1941-2008`
- `crates/newvolim-server/src/job_store.rs:3340-3450`
- `crates/newvolim-server/src/job_store.rs:4130-4345`
- `crates/newvolim-server/src/main.rs:7138-7185`

Create one `JobDefinitionDescriptor`/`JobHandler` registry entry that owns all of those behaviors.
Erasure to strings and JSON happens once at the persistence/plugin boundary. Built-in call sites
cannot construct a mismatched ID/payload/contract. External jobs implement the same interface via an
adapter.

### 9. Endpoint descriptors document but do not enforce contracts

Only a small subset of roughly 170 routes has descriptors. Descriptors are path strings plus phantom
request/response types; they do not encode path/query parameters, errors, content type, streams, or
WebSockets, and do not generate the Axum route, client call, or access-policy entry. Many actual wire
DTOs remain duplicated in server/UI, including gates, image descriptors, frame messages, and scene
settings.

Evidence:

- `crates/newvolim-protocol/src/endpoint.rs`
- `crates/newvolim-server/src/main.rs:2800-2920`
- `crates/newvolim-ui/src/api.rs:432-2039`

Use a route declaration macro or generated service trait to produce:

- typed path/query/body/response/problem types;
- Axum registration;
- browser URL and client method;
- access-policy operation; and
- an inventory test/documentation entry.

Move all actual wire types to `newvolim-protocol`; store/runtime representations remain private and
use explicit `From`/`TryFrom` adapters. Standardize failures as `ApiProblem { code, message, details,
current_revision }` rather than `(StatusCode, String)`.

### 10. Render planning does not fully own backend or composition choice

The server planner admits `PortableScene`, but the portable executor independently chooses demand
Palace, static Palace, or WGPU. Overlay ownership is represented independently by `OverlayPlan`,
`RouteOverlayPlan`, native manual partitioning, and attachment revision flags. The portable call site
collapses distinct ownership categories back into a boolean. This permits double drawing or missing
content despite having a planner.

Evidence:

- `crates/newvolim-server/src/render_planner.rs`
- `crates/newvolim-server/src/main.rs:1725-2005`
- `crates/newvolim-portable/src/routes.rs:1681-1952`
- `crates/newvolim-portable/src/routes.rs:2211-2302`

Planning should return an ordered set of **fully concrete** backend plans. An executor executes one
plan and returns a typed rejection; it never chooses a renderer internally. A single
`CompositionPlan` lists every semantic layer/primitive group, owner, depth mode, and expected
attachment revision. `ExecutedFrame` proves exactly which entries were consumed. Final composition
must reject missing or multiply-consumed entries.

### 11. One legacy 2D renderer remains

`CalibratedPlaneTiles` renders transformed/multi-image grids with fixed L0 DOM images and
server-composited display recipes. It bypasses shared raw chunks, WebGL compositing, lifecycle, cache,
and categorical rasters.

Evidence: `crates/newvolim-ui/src/app.rs:19199-19266`.

Extend source plans with per-level calibration/transforms and composite calibrated raw chunks in
`RawPlaneSurface`. Main, analysis, and transformed multi-image planes should then share
`PlaneRenderController`; policy selects tools and overlays, not another renderer.

### 12. Cache fetch ownership is not cancellation-safe

`ResourceCache` uses manual `claim_fetch`/`release_fetch`. A dropped task can strand a key in flight,
forcing waiters to poll until timeout. Pins can likewise outlive their intended presentation if
release paths are skipped.

Evidence:

- `crates/newvolim-ui/src/resource_cache.rs:61-99`
- `crates/newvolim-ui/src/app.rs:19881-20155`

Return RAII `FetchClaim` and `PresentationPin` guards. Dropping a fetch claim releases it and notifies
waiters; successful insertion consumes the claim. Replace polling with waiter notification. Add
cancellation tokens so superseded plane requests stop decoding work.

### 13. NGFF discovery still has two classifiers

Incremental and legacy/startup discovery use separate classification functions and can disagree on
containers, arrays, labels, overlays, or image boundaries.

Evidence:

- `crates/newvolim-server/src/main.rs:14745-14910`
- `crates/newvolim-server/src/main.rs:14914-15420`

Create one reusable `NgffNodeClassifier -> NgffNodeKind`, used by full scan, incremental scan,
publication validation, overlay discovery, explicit registration, and job dataset selection.

### 14. Source and coordinate identity is still partly optional/raw

Chunk requests allow optional `source_key` and timepoint and expose raw `[u32; 3]` arrays. Missing
identity can fall back to mutable scoped-session state. Plane presentation identity also omits the
plane, so correctness currently depends on component remount behavior.

Evidence:

- `crates/newvolim-protocol/src/lib.rs:1680-1707`
- `crates/newvolim-server/src/source_chunk_service.rs:46-157`
- `crates/newvolim-ui/src/app.rs:14700-14717`
- `crates/newvolim-ui/src/app.rs:19124-19131`

Require `SourceIdentity { dataset_id, publication, source_revision, layer_instance, timepoint }` and
typed `Xyz<ChunkIndex>` at the wire boundary. Add `OrthogonalPlane` to `RawPlaneIdentity`. Carry
`VoxelIndex`, `VoxelFocus`, `PlanePoint`, and `WorldPoint` through navigation/rendering and convert
only at storage/GPU adapters.

### 15. `Session` remains a service locator rather than an owner boundary

The root UI `Session` is still a 25,000-line module with nearly 200 async spawn sites. `JobStore` and
the pure `CatalogStore` are good starts, but analysis, plate, workspace commands, rendering,
annotations, and navigation still expose public signals and mutate each other.

Recommended extraction order:

1. `DatasetWorkspace` plus `DatasetCommandBus`;
2. `AnalysisStore`;
3. `PlateStore`;
4. `RenderStore`/`PlanePaneController`;
5. annotation/tool stores scoped to a workspace.

Components should dispatch typed events and subscribe to projections. They should not directly set
signals owned by another domain.

## P2: targeted hardening

- Make `ResourceLifecycle::Failed` terminal until a new request. Separate `is_current` from
  `can_transition`; currently a failed request can transition back to presenting/refining.
- Store nonzero `PinnedDatasetVersion` internally. Keep `Option<DatasetVersion>` only at legacy wire
  boundaries instead of giving version zero semantic meaning everywhere.
- Use typed job result/event enums for built-ins; reserve schema-tagged opaque JSON for plugins.
- Build revisioned `JobProjectionEvent { revision, upserts, removals }` rather than polling full job
  details/logs and inferring `Running` in the browser.
- Make retry policy definition-owned; do not retry every terminal state by default.
- Construct `JobStore` with validators/registries installed, then call explicit `recover()`.
- Persist dataset versions/publications in SQLite or use file locking plus file/directory `fsync`;
  fixed `.tmp` plus rename is not multi-process safe or fully crash-durable.
- Prune render-dispatch generations when a socket/view session closes.
- Share a `PreparedScientificScene` builder between interactive rendering, movie frames, thumbnails,
  and exports.
- Use cheap job summaries or maintained batch projections; batch summaries should not read every
  child's logs.
- Introduce typed `WorkspaceRoute` and popstate restoration, or explicitly document that browser
  history is not supported.

## Reuse map

| Concern | One reusable authority | Consumers |
|---|---|---|
| Catalog | `CatalogSnapshot` + `NgffNodeClassifier` | browser, jobs, plates, moves, publication |
| Dataset identity | `DatasetRecord`/`PublicationVersion` | sessions, caches, jobs, links, invalidation |
| UI async work | keyed lifecycle reducer | dataset tabs, analysis, plates, render, annotations |
| 2D images | `PlaneRenderController` + `RawPlaneSurface` | main, analysis, calibrated multi-image |
| Cached resources | `ResourceCache` + RAII claims/pins | chunks, label tiles, plans, thumbnails |
| Jobs | `JobDefinitionDescriptor` + `JobStateMachine` | forms, validation, execution, cleanup, UI actions |
| APIs | generated typed route declaration | protocol, Axum, browser client, access policy |
| Rendering | `RenderPlan` + `CompositionPlan` | Palace native/demand/static, WGPU, movies |
| Scientific scene | `PreparedScientificScene` | interactive, movie, thumbnail, export |
| Coordinates | typed voxel/plane/world wrappers | protocol, navigation, CPU/GPU/storage adapters |

## Recommended implementation sequence

1. **Atomic catalog/publication:** immutable `CatalogSnapshot`, durable publication outbox, publishing
   job state, authoritative publication identity, and scoped-session validation.
2. **UI identity isolation:** `DatasetWorkspace` command owner, strict token-at-commit checks,
   `AnalysisStore`, and `PlateStore`.
3. **Job correctness:** exhaustive job state machine, durable multi-input pins, read/write leases,
   definition-owned mutation contracts, and cleanup on every failed attempt.
4. **Atomic batch admission:** output reservations and one durable batch/children commit.
5. **Registry completion:** one job descriptor registry and generated UI/server capabilities.
6. **Render closure:** concrete backend plans and one composition-ownership proof.
7. **Renderer/cache reuse:** remove `CalibratedPlaneTiles`; add RAII cache claims and cancellation.
8. **Protocol closure:** migrate remaining DTOs, generate routes/clients/policy, and finish typed
   coordinate/source identity.
9. **Discovery closure:** remove the legacy classifier after characterization fixtures prove the
   unified classifier produces the intended catalog.
10. **Decompose the root UI module:** move orchestration into the owners above; leave `Session` as a
    small composition root.

## Required invariant tests

Prefer a small number of state-machine and transaction tests over broad UI replay:

- A stale workspace/analysis/plate completion cannot mutate the active projection, including after
  closing and reopening the same dataset.
- A job cannot be `Succeeded` unless its publication ID is visible in the installed catalog
  snapshot.
- Readers see either the old complete catalog snapshot or the new complete snapshot, never a mix.
- Every multi-input job either holds matching versions/leases for all inputs or does not start.
- A failed batch admission launches zero children and leaves zero output reservations.
- Every legal job event has one transition; every illegal event is rejected without mutation.
- Every render semantic is consumed exactly once by the backend or final compositor.
- A dropped cache fetch releases its claim and wakes waiters.
- Full scan, incremental scan, and publication classify the same NGFF fixture identically.

## 2026-10-31 implementation-status appendix

This appendix audits the current tree against every numbered finding and P2 hardening item above.
“Implemented” means the correctness boundary described by the finding has one production authority
and focused invariant coverage. It does not mean that every large module has reached its ideal final
size or that private/external wire bodies can never be represented opaquely at an explicit adapter.

| # | Status | Current authority/evidence | Boundary/assumption |
|---|---|---|---|
| 1 | **Implemented** | `DatasetPublication` is a durable, idempotent outbox intent; separate-output jobs cannot become `Succeeded` before acknowledgement. `LiveCatalogSnapshot` replaces all catalog maps as one `Arc`. Job/publication documents use stable sidecar locks, unique `create_new` temporaries, file sync, atomic rename, and parent-directory sync (`job_store.rs`, `main.rs`). | The catalogue acknowledges only after installing the publication; recovery replays the same idempotent path. |
| 2 | **Implemented** | Opaque stable `DatasetId`, canonical `DatasetRecord`, `CatalogIdentityIndex`, nonzero publication versions, fingerprints, and root/revision checks replace presentation slugs as internal identity (`newvolim-protocol`, catalog/session code in `main.rs`). | An external writer must publish immutable data or call the invalidation/publication API; silently rewriting chunks in place is outside ROZT's observable contract. |
| 3 | **Implemented** | Workspace identity is token + opaque dataset ID + nonzero publication + source revision. `DatasetWorkspace`, `DatasetCommandBus`, and domain owners reject stale completions, including close/reopen and same-name/new-publication cases (`dataset_workspace.rs`, `tab_workspace.rs`, `app/dataset_workspace.rs`). | Presentation names remain UI adapters only. |
| 4 | **Implemented** | `AnalysisStore` uses exhaustive `AnalysisQueryKey` variants and `PlateStore` uses typed plate/field/display/generation keys; both own token-at-commit lifecycles and stale-result tests (`request_store.rs`, `plate_store.rs`). | Serialized URLs are outputs of keys, never request identity. |
| 5 | **Implemented** | `JobStateMachine::apply` is the lifecycle authority. Durable cancellation/cleanup intents, output reservations, and batch journals predeclare every child, reserve all outputs before persistence, mark the batch committed before launch, and roll back every uncommitted child during recovery (`newvolim-protocol/src/lib.rs`, `job_store.rs`). | Launch happens only after the durable admission commit. |
| 6 | **Implemented** | Each manifest owns every complete `PinnedDatasetInput` (locator, source revision, nonzero publication, access). The scheduler acquires all leases in stable order and validates every pin while the leases are held; V1 pins are hydrated and rewritten before execution (`job_store.rs`). | Legacy wire versions are adapted at the persistence boundary. |
| 7 | **Implemented** | Each descriptor owns one first-class `MutationContract`: access, namespaces, publication, cleanup, invalidation, and hooks derive from it (`job_store.rs`). | Definition-specific computation remains behind the descriptor-owned handler. |
| 8 | **Implemented** | The exhaustive `JobDefinitionDescriptor` registry owns payload validation, typed legacy-result decoding, embedded dispatch, mutation/publication/cleanup policy, retry/resources, and artifact inventory. Parity tests cover every built-in (`job_store.rs`, `job_definition.rs`). | Explicit plugins may carry schema-tagged opaque payloads by contract. |
| 9 | **Implemented** | Server routing, shared endpoint DTOs, browser URL generation, and access policy derive from `RouteContract`; `ApiProblem` is normalized centrally. Inventory tests reject raw Axum API routes, independent versioned policy paths, and missing policy/contracts (`endpoint.rs`, `access_policy.rs`, `main.rs`, UI API code). | Private or external bodies use an explicit opaque contract marker rather than bypassing the route authority. |
| 10 | **Implemented** | Plans select exact `PortableDemandScene`, `PortableStaticScene`, or `PortableWgpuScene` backends before execution. The executor executes or rejects that plan, while `CompositionPlan`/`ExecutedComposition` prove every semantic is consumed exactly once (`render_planner.rs`, render dispatch in `main.rs`). | Server-owned fallback creates a new concrete plan rather than silently changing the admitted plan. |
| 11 | **Implemented** | `CalibratedPlaneTiles` is removed. Main, analysis, and calibrated/multi-image planes use `RawPlaneSurface` and shared raw resources (`app.rs`, plane rendering modules). | No correctness gap identified. |
| 12 | **Implemented** | `FetchClaim`/residency claims and `PinGuard` are RAII owners. One-shot notifications wake waiters on insert or abandonment; pane cancellation tokens stop superseded fetch/decode/batch-insert work without polling (`resource_cache.rs`, `newvolim-residency`, render stores). | Cancellation is scoped per semantic pane request. |
| 13 | **Implemented** | `NgffNodeClassifier` in the server catalog code is shared by full/incremental discovery and publication classification, with parity fixtures (`main.rs`). | Moving all remaining orchestration out of `main.rs` is cleanup, not a second classifier/correctness path. |
| 14 | **Implemented** | Required `SourceIdentity` carries stable dataset ID, nonzero publication, source revision, layer instance, and timepoint. Typed `Xyz`/`Zyx`, `OrthogonalPlane`, plane/chunk requests, and voxel wrappers cross service boundaries; sessions validate the exact source identity (`newvolim-protocol`, source chunk service, UI API). | Raw storage/GPU arrays are permitted only at explicit adapters. |
| 15 | **Implemented** | Dataset/workspace, annotation, measurement, feature, segmentation, analysis, plate, presentation, placement, and render owners communicate through commands/projections. `RenderStore`/`PaneRenderSession` own pane runtime authority; the root `Session` is held below its structural field budget with no compatibility aliases (`app.rs`, `app/render_store.rs`). | Further splitting `app.rs` is maintainability work, not an alternate state authority. |

### P2 reconciliation

- **Implemented:** `ResourceLifecycle::Failed` is terminal for its request generation.
- **Implemented:** internal job pins use nonzero `PinnedDatasetVersion`; zero/optional versions are
  confined to explicit legacy decoding/adaptation.
- **Implemented:** built-in results and lifecycle records use tagged `JobResultDocument` and
  `JobLifecycleEvent`; only schema-tagged `OpaquePluginPayload` remains opaque.
- **Implemented:** `JobProjectionEvent { revision, upserts, removals }` and cheap maintained batch
  summaries are server-owned projections; clients need not derive lifecycle from logs.
- **Implemented:** retry policy is definition-owned.
- **Implemented:** `JobStore::recover` requires the validator and hooks as typed arguments and
  installs them exactly once; unconfigured recovery is not representable through that API.
- **Implemented:** dataset versions, jobs, batches, lifecycle, cleanup, and publication documents
  share locking, unique exclusive temporary creation, file sync, atomic rename, and directory sync.
- **Implemented:** socket/view close prunes render-dispatch generations.
- **Implemented:** interactive frames, movies, thumbnails, and exports share
  `PreparedScientificScene` preparation.
- **Implemented:** batch summaries fold maintained `JobSummary` state without reading child logs.
- **Implemented:** `WorkspaceRoute` and popstate restoration are typed.

### Maintained boundary assumptions

The only unavoidable data-coherency assumption is at the external-writer boundary: a writer outside
ROZT must either publish immutable data or call the invalidation/publication API after changing a
dataset. ROZT cannot cheaply detect an arbitrary in-place rewrite whose filesystem-visible identity
does not change. Explicit opaque plugin/private payload markers, storage/GPU array adapters, and
continued source-file decomposition are documented boundaries or maintenance work, not unfinished
correctness authorities.
