# ROZT code-path unification audit

Status: audit and refactoring proposal, 2026-10-30. This document records evidence and a migration
order; it does not authorize deleting compatibility paths without the stated characterization or
migration checks.

## Implementation update — 2026-10-30

The first unification pass is implemented. `Session` now composes owned catalog, jobs, and tokened
tab-workspace stores; catalog rows are a pure tested projection. Main and Analysis use one
`RawPlaneSurface`, one generation/semantic-key lifecycle, and shared bounded cache coordination;
the old canvases were removed. The 3-D server/WebGPU path uses the same lifecycle contract.

The server now has a capability-checked render plan and refuses the old root-only Vulkan fallback
when it cannot preserve the scientific display. Overlay ownership is explicit at the planner/
executor boundary. Source-chunk routes share immutable validation/read coordination. Built-in jobs
bind IDs, versions, and payloads through typed definitions, while catalog and core job HTTP types
and endpoints live in `newvolim-protocol`.

Every supported dataset publication has a persisted monotonic `DatasetVersion`. Versions are part
of source/cache identities, job drafts pin concrete versions, in-place and separate job outputs
bump them before becoming visible, and external publishers have an explicit invalidation endpoint.
The remaining legacy/removal work described below is incremental scope, not a prerequisite for
these invariants.

## Executive summary

ROZT has strong low-level pieces—strict Rust payloads, versioned snapshots, a fail-closed access
policy, binary render contracts, reusable source caches—but too many high-level decisions still live
in parallel implementations. The largest correctness risk is not ordinary code duplication. It is
that two paths which appear equivalent preserve different scientific or UI semantics.

The highest-value consolidation is:

1. one typed endpoint and job-definition registry;
2. explicit dataset version and view identity;
3. one render planner with capability-preserving backends;
4. one state machine per asynchronous pane/resource lifecycle;
5. one plane-view engine shared by the main and analysis viewers;
6. one indexed catalog model projected into file, job, plate, and move views; and
7. shared identity/display/revision infrastructure for spatial entities without collapsing their
   distinct storage models.

Refactoring should proceed behind characterization tests and typed adapters. Merely moving the
current 24,000-line UI module into several files would not solve state ownership or duplicated
behavior.

## P0: correctness and contract risks

### 1. Render fallbacks can silently remove scene content

The primary volume path can represent multiple image instances, transforms, annotations, masks,
markers, and depth-aware overlays (`newvolim-server/src/main.rs:1746-1898`). On failure, the final
Vulkan fallback calls `render_palace_native` with only the root and empty transfers/annotations/
masks/markers (`main.rs:1994-2016`, `2040-2062`). Orthogonal fallback similarly loses the current
display recipe, per-plane focus/zoom, multiple layers, and time-aware state
(`main.rs:16245-16274`). A response may therefore be technically successful but scientifically
different.

Target:

```text
RenderIntent
    -> RenderPlanner
    -> RenderPlan { required semantics, backend, resources, overlays, quality }
    -> exactly one BackendExecutor
    -> FrameOutcome { attachments, telemetry }
    -> exactly one Encoder
```

Each backend advertises capabilities. The planner may choose only a backend which preserves every
required semantic. An executor must never choose another backend internally. If no backend can
render the plan, return a typed rejection instead of a degraded frame.

### 2. Dataset cache identity does not identify pixel content

`zarr_metadata_revision` hashes array metadata but not chunk content
(`main.rs:7107-7201`). That revision participates in decoded chunk/cache identity
(`newvolim-portable/src/session.rs:3810-3855`) and browser `source_key`
(`portable/routes.rs:4531-4538`). `evict_dataset` does not invalidate all pixel caches
(`main.rs:1077-1100`), while rescan considers a root-path change rather than in-place pixel changes
(`main.rs:10868-10879`). Replacing chunks in place can therefore leave a valid-looking stale image.

Target: a persisted monotonic `DatasetVersion`, bumped for every ROZT-known publication or mutation,
used in all server and browser cache keys. External writers must call an invalidation endpoint or
publish immutable stores; arbitrary in-place changes cannot be inferred reliably from NGFF metadata.

### 3. Main and analysis 2D viewers duplicate the same renderer

`AnalysisRawPlaneCanvas` (`newvolim-ui/src/app.rs:14342`) and `RawPlaneCanvas` (`app.rs:18751`)
duplicate request generations, cancellation, cache pins, old-image reprojection, settle delay,
progressive batches, and error handling. `ImagePaneCore` (`14555`) independently duplicates much of
`OrthoPane`/`OrthoPaneLeaf` (`19808`, `21332`). Improvements and regressions consequently land in
only one viewer.

Target: `PlaneRenderController` + `RawPlaneSurface`, then one `PlanePaneCore` parameterized by plane,
cut, display recipe, overlays, tools, and cache policy. Analysis is an XY instance with reduced
capabilities and independent display state, not a second image renderer.

### 4. Render lifecycle is encoded as unrelated flags

Signals such as `volume_inflight`, `ortho_dirty`, `browser_busy`, and `channel_inflight`
(`app.rs:1661`, `1699-1702`) are changed across socket, WebGPU, reply, and status paths
(`9805`, `10318`, `11143`). Contradictory combinations permit stale frames, permanent “waiting,” or
disappearing content.

Target per pane:

```text
Idle
Requested { generation, semantic_key, backend }
Presenting { generation, semantic_key }
Refining { generation, semantic_key }
Failed { generation, semantic_key, error }
```

Every asynchronous completion carries its generation and semantic render key and is ignored if
stale. Dataset/tab restoration needs an equivalent lifecycle token rather than refresh countdowns.

### 5. Jobs are a distributed string/JSON protocol

`JobSubmission` associates a string `definition_id` with `serde_json::Value`
(`newvolim-protocol/src/lib.rs:68-80`). Definitions are manually assembled
(`newvolim-server/src/job_store.rs:549-700`) and separately matched for validation, resources,
artifacts, execution, and cleanup (`job_store.rs:999-1204`, `2102-2159`, `3024-3110`,
`3781-3865`). UI code repeats IDs and serialization (`app.rs:3511-3697`); several paths silently
replace serialization failure with a default JSON payload, and bead analysis hand-spells camelCase
(`app.rs:16947-16964`). Rust cannot check that all these string matches refer to the same type.

Target: a typed `JobDefinition` trait and erased registry only at the persistence/transport edge:

```rust
trait JobDefinition {
    type Payload: Serialize + DeserializeOwned + JsonSchema;
    const ID: JobDefinitionId;
    const VERSION: u32;

    fn input_contract(&self) -> JobInputContract;
    fn output_contract(&self) -> JobOutputContract;
    fn validate(&self, context: &SubmitContext, payload: &mut Self::Payload) -> Result<()>;
    fn run(&self, context: JobContext, payload: Self::Payload) -> JobResult;
}
```

Typed client constructors must bind ID and payload. Decode once after registry lookup. Serialization
errors are returned, never defaulted.

### 6. Job dataset selectors do not express compatibility

The jobs page historically used one flat dataset list for unrelated workflows. The current reusable
`catalog_choices::image_dataset_choices` removes overlay-only entries and retains source/path, but it
cannot decide that bead analysis needs particular channels, measurement needs a label result, or
registration needs a common named channel.

Add shared contracts:

- `JobInputContract`: dataset count/kinds, axes/dimensionality, channel count and semantic/named
  channels, required labels/objects/tables;
- `JobOutputContract`: in-place/separate/collection, suffix and conflict policy; and
- `DatasetCompatibility { eligible, reasons, resolved_inputs }`.

The same server validator drives picker filtering and final submission. The UI may optionally show
ineligible datasets with reasons. Never infer job compatibility from the visual catalog tree.

### 7. Important HTTP contracts are still duplicated

Catalog types exist independently in server `main.rs:2227-2285` and UI `api.rs:850-910`; source
kinds have already diverged. Annotation and feature summaries are likewise copied between server
stores and UI (`annotation_store.rs:23-46`, `feature_store.rs:57-143`, `api.rs:398-417`,
`916-942`, `1230-1305`). The UI API module still defines many wire types despite the shared protocol
crate.

Target:

- `newvolim-protocol`: every HTTP/socket request and response type;
- domain/store crates: private runtime types and explicit `From`/`TryFrom` adapters; and
- UI `api.rs`: endpoint declarations, typed client calls, and protocol re-exports only.

Add typed endpoint descriptors binding method, path, request, and response. This directly prevents
another camelCase mismatch without requiring route generation on day one.

## P1: architecture consolidation

### 8. `Session` owns nearly the entire application

`newvolim-ui/src/app.rs:1381` begins a several-hundred-field owner spanning catalog, tabs, jobs,
annotations, SAM, analysis, navigation, rendering, and caches. Dataset-scoped state must be reset and
restored manually, enabling unrelated responses to mutate the active workspace.

Split state by ownership, not file size:

- `CatalogStore`;
- `JobStore`;
- per-tab `DatasetWorkspace` owning descriptor, layers, navigation, selections and display recipes;
- `AnnotationStore`/spatial-layer adapters;
- `AnalysisStore`; and
- `RenderSession` per pane/workspace.

The root session composes these. Immutable decoded resources live in a shared `DatasetResourcePool`;
panes own independent display recipes and navigation.

### 9. Tab restoration is a race/countdown protocol

`DatasetTabCache`, `cache_active_tab`, and `restore_cached_tab` (`app.rs:1293`, `2412`, `2452`) rely
on `pending_tab_snapshot`, shared/default snapshots, and a count of metadata refreshes
(`1418-1431`, `5648-5658`). Reordered requests can apply a snapshot to the wrong lifecycle phase.

Use `Opening { token } -> MetadataReady -> Restoring { snapshot } -> Ready`, and require the token
on every completion. Continue using `ViewerSnapshot` as the sole durable format for tabs, bookmarks,
shared views, and movie keyframes.

### 10. Backend selection is nested in two routing trees

The server chooses native Palace, portable, then raw Vulkan (`main.rs:1693-2037`); portable routing
independently chooses demand residency, static Palace, then WGPU (`portable/routes.rs:1857-1929`).
Typed backend rejections are collapsed into concatenated strings. Move all selection into the one
`RenderPlanner` described above; executors become single-purpose.

### 11. Overlay ownership is implicit

Native Palace decides GPU/CPU mask and point rendering (`main.rs:1763-1798`); portable routes mutate
session clones into prepared/deferred modes (`portable/routes.rs:1823-1843`); server compositing then
interprets renderer booleans (`main.rs:1955-1964`). This can double-render or omit primitives.

Use an `OverlayPlan` listing primitive groups with exactly one owner. Backend output reports consumed
groups; one final compositor owns every remainder.

### 12. View identity is hidden task-local state

`REQUEST_VIEW_SCOPE` is task-local and manually propagated through blocking tasks
(`main.rs:852-906`); `session_key` reads it implicitly (`870-876`). A missed propagation can address
another tab's mutable recipe.

Pass `ViewId`/`ViewSessionKey { view_id, dataset_id }` explicitly. `DatasetRuntime` owns immutable
readers and caches; `ViewSession` owns mutable presentation state.

### 13. Coordinate types exist but raw axis integers remain

The protocol has `PlaneFrame` and `OrthogonalPlane` (`newvolim-protocol/src/lib.rs:1717-1762`), yet
portable crops/viewports and socket requests use numeric cut axes and manual permutations
(`portable/routes.rs:3758-3780`, `3963-3980`; `main.rs:2147-2203`, `16245-16255`). Placement also
reverses matrices manually (`main.rs:1535-1554`).

Use `OrthogonalPlane`, `PlaneFrame`, and typed `Xyz<T>`/`Zyx<T>` throughout. Raw indices and
`[2], [1], [0]` should appear only in small tested adapters at library boundaries.

### 14. Async caches duplicate coordination logic

Source chunks, scene chunks, and label tiles have independent in-flight waiting, pinning, LRU, byte
accounting, and metrics (`app.rs:156`, `1712`, `18460-18574`, `19626`, `19715`). Extract generic
coordination as `ResourceCache<K,V>` while retaining distinct keys, budgets, decoders, and eviction
policies. Do not force unlike payloads into one storage format.

Server chunk routes also duplicate source validation, layer/channel lookup, timepoint handling, and
display mutation (`main.rs:5089-5151`, `5206-5296`). Introduce `SourceChunkService`; immutable source
reads must not mutate `ChannelState`. Use one versioned binary batch envelope with shared
encode/decode code.

### 15. Catalog traversal has several authorities

The move picker detects Zarr by markers/suffix (`main.rs:8485-8573`), unified NGFF discovery parses
group facts (`14170-14297`), older discovery separately recognizes multiscales/groups/arrays
(`14303-14400`), and presentation applies more naming conventions (`14701-14720`). These disagree on
what constitutes a dataset and repeat expensive traversal.

Make the index own a typed tree:

```text
CatalogNode
  PathKind = Directory | ZarrStore | NgffImage | NgffScene |
             Overlay | Plate | Collection
```

File listing, move destinations, job pickers, plates, overlays, and publication project from this
tree. Directory traversal stops once at Zarr stores. The current move-picker fix—show only branches
leading to Zarr or empty destinations—is an interim projection, not a second permanent authority.

#### Incident: overlays can escape collapsed image branches

The front-page row builder currently separates overlays from images, walks directory visibility,
then reattaches overlays (`newvolim-ui/src/app.rs`, `dataset_browser_rows`). A leftover-map fallback
intended only for search results used to append *every* unattached overlay at root. Collapsing the
directory containing an image therefore hid the image, left its overlay in the map, and displayed
that overlay under an unrelated collapsed branch. Filtered trees separately treated automatic
expansion as stronger than an explicit collapse. These were deterministic model errors which
looked random because they depended on the current expansion and filter projection.

The immediate repair makes parent presence distinct from parent visibility: an overlay may appear
standalone only when a search/filter result contains no matching parent image; an existing but
collapsed parent keeps its overlays hidden. Explicit filtered-tree collapse now overrides automatic
expansion, and ordinary collapse removes descendant expansion state. This policy has a native unit
test, but the row builder remains embedded in the DOM module and is too easy to violate again.

Refactor target:

```text
CatalogIndex                         (authoritative nodes and parent/overlay edges)
    -> CatalogQuery                  (source, text, metadata predicates)
    -> CatalogProjection             (typed visible tree; every row has ParentId)
    -> CatalogTreeState              (expanded/collapsed NodeId set)
    -> Vec<CatalogRow>               (pure, native-tested projection)
    -> DOM rendering                 (no hierarchy reconstruction or orphan fallback)
```

Required invariants:

- a non-root row is emitted only if its parent row is emitted and open;
- an overlay with a known image parent never chooses its own directory placement;
- standalone overlay search results carry an explicit `FilteredOrphan` row kind and source-parent
  identity rather than falling out of a leftover collection;
- filtering, rescans, and expansion changes are pure inputs to one projection, not separate DOM
  update paths; and
- stable DOM keys identify projected nodes, while row contents remain reactive to the canonical
  projection revision.

### 16. Spatial feature families duplicate lifecycle, but should not share storage

Labels, vector annotations, object tables, tracking, SAM work areas, and landmarks have different
persistence and editing semantics. They nevertheless repeat identity, visibility, selection,
revision, review, trash, provenance, color/opacity, and card presentation.

Introduce common `LayerId`, `LayerRevision`, `EntityRef`, `CoordinateSpace`, `Provenance`, capability
flags, display style, selection, and optimistic revision contracts. Use adapters for vector geometry,
categorical raster, object tables, tracking graphs, and SAM drafts. Share `LayerCardShell` and common
controls; do not pretend these scientific formats are one data model.

Label selection currently has two owners: per-layer `LabelUiState` and legacy
`ProofreadState::selected` (`app/proofread.rs:864`). Migrate to one per-layer selection store before
removing the fallback. This is a likely source of “selected in 2D but no selection in ribbon/3D.”

### 17. Access policy and route registration can drift

The fail-closed policy is good, but the policy table (`access_policy.rs:18-55`) and Axum router
(`main.rs:2823-3365`) are linked by a test which parses Rust source text
(`access_policy.rs:1034-1090`). Define one operation registry/macro that installs route and policy
together and yields a stable `OperationId` for capabilities and audit.

Finalize audit entries after handler execution with outcome/status and stable affected IDs/revisions.
Do not log sensitive request bodies; domain code supplies audit targets.

### 18. JSON is used where resources are not actually dynamic

Raw JSON is justified for arbitrary measurement cells. It is not justified for surface mutations,
proofread status, selected-object envelopes, or job lifecycle resources (`surface_controls.rs:25-176`,
`proofread.rs:467-730`, `app.rs:8026-8445`). Add typed mutation/status responses and a `ScalarValue`
only for truly open table values.

Metadata conversion also serializes one Rust type to JSON and deserializes another
(`main.rs:4436-4441`). Move the canonical schema to a shared crate or use explicit `TryFrom` adapters.

### 19. HTTP and WebSocket lifecycle code is repeated

`view_get`, mutation helpers, and JSON helpers live privately in the UI monolith
(`app.rs:12088-12175`), while some submodules bypass them. Extract a typed WASM HTTP client with
central auth/CSRF/view headers, cancellation, and `ApiError`; domain clients sit above it.

Jobs and frame sockets independently implement generations, close/error callbacks, reconnect, and
timers (`app.rs:3451`, `9805`). Share `ReconnectSocket<T>` lifecycle/backoff/visibility while leaving
payload processing domain-specific.

## Legacy and removal ledger

### Candidates which appear removable after a normal check

- UI definition-only helpers: `LabelUiState::selection_variants`, `Session::any_image_visible`,
  `Session::set_image_layer_translation`, `ProofreadState::shows_fragments`, and
  `tracking_view::current_detection`.
- Test-only `newvolim-render` first-generation `RenderRequest`/`RenderAdmission`/`FrameDescriptor`
  and `BrickPool`, if no planned consumer exists.
- `SocketRequest::Frame`: still deserializable but always rejected; remove variant and tests after
  confirming no released client sends it.
- Old whole-level portable orthogonal functions after their useful assertions are moved to viewport
  tests.

### Remove only after migration/instrumentation

- HTTP `POST /v1/frame`; no current UI caller was found, but check external clients first.
- Old orthogonal socket reply path once raw WebGL supports all ordinary grids.
- Calibrated server-image fallback only after calibrated client sampling exists.
- Silent semantic-loss Vulkan/orthogonal fallbacks after capability-based planning.
- Old dataset/overlay discovery after the typed catalog index becomes authoritative.
- `model.train-sam2-decoder` alias after stored job manifests migrate.
- SAM `z`, numeric review IDs, and numeric selected-label compatibility fields after persisted-data
  migrations report zero legacy reads.
- Legacy browser clipboard fallback only after browser-support policy permits it.

## What should remain distinct

- 2D WebGL and 3D WebGPU/server rendering use different algorithms. Share lifecycle, planning,
  resource identity, and telemetry—not shader implementations.
- Analysis needs independent display settings and fewer tools, but should reuse the plane engine and
  immutable dataset resources.
- Calibrated non-coincident grids require an explicit backend adapter today.
- Labels, annotations, SAM, objects, tracking, and landmarks need common interaction contracts but
  distinct persistence adapters.
- Specialized job parameter forms are legitimate. Dataset/output/validation/submission scaffolding
  should be shared; domain-specific controls should not be generated blindly from JSON Schema.

## Migration roadmap

### Phase 0 — characterize and instrument

- Capture representative 2D/3D/multi-image/overlay render outcomes and cache telemetry.
- Add tests proving fallback semantic equivalence where it is claimed.
- Instrument legacy readers/routes before removal.

### Phase 1 — contracts first

- Move duplicated HTTP/socket types into `newvolim-protocol`.
- Add endpoint descriptors and central typed HTTP client.
- Add typed job registry/client submission; eliminate serialization defaults and handwritten bead
  JSON.
- Add job input/output compatibility contracts and use them in every job picker.

### Phase 2 — explicit identity and lifecycle

- Add `DatasetVersion`, `ViewId`, `DatasetRuntime`, and `ViewSession`.
- Make all cache keys and async completions revision/generation aware.
- Replace tab restoration countdown and pane render booleans with typed state machines.

### Phase 3 — rendering and chunks

- Add `RenderIntent`, `RenderPlan`, backend capabilities/rejections, `OverlayPlan`, and
  `FrameOutcome`.
- Move all fallback policy into one planner.
- Unify frame attachments/telemetry/encoding.
- Add `SourceChunkService` and one shared versioned binary batch.

### Phase 4 — UI/resource reuse

- Extract generic async resource-cache coordination.
- Deduplicate analysis/main raw plane rendering and pane shell.
- Move dataset-scoped fields into `DatasetWorkspace`; reuse `DatasetResourcePool` across panes.
- Consolidate per-layer selection ownership.

### Phase 5 — catalog and spatial workflows

- Make the typed catalog index the sole traversal/classification authority.
- Project all dataset selectors and directory trees from it.
- Add spatial-layer identity/capability/display contracts and shared card shell one family at a time.
- Couple access policy, route registration, and outcome audit.

### Phase 6 — delete compatibility code

- Migrate persisted formats and stored jobs.
- Require zero observed legacy reads over an agreed interval/test corpus.
- Remove the candidates listed above and their parallel tests/configuration.

## Definition of success

- One typed request/response source exists for every endpoint.
- A job ID cannot be paired with the wrong payload type in ordinary Rust code.
- A dataset picker can explain eligibility using the same validator as submission.
- Every presented frame corresponds to one semantic render key and one explicit plan.
- Fallback cannot silently omit a layer, overlay, transform, timepoint, or display recipe.
- Replacing a dataset through supported workflows invalidates every server/browser pixel cache.
- Main and analysis views share the same 2D render engine and immutable cache.
- Dataset/tab state is owned per workspace, not reset through a global signal collection.
- Catalog traversal and dataset classification happen in one indexed service.
- Legacy paths have owners, counters, removal conditions, and no indefinite “temporary” status.
