# ROZT post-refactor correctness and reuse audit

## Final closure checkpoint (2026-10-31)

All P0 and P1 findings recorded below, plus the follow-up parallel audit findings, are closed in
the current tree. The authoritative checklist and evidence are in
`docs/audits/ROZT_CORRECTNESS_REMEDIATION_2026-10-31.md`. The original findings and line references below are
retained as audit history; they describe the pre-refactor implementation and are superseded by
that checklist and this checkpoint.

- UI state is owned per server-qualified dataset tab. Workspace, annotation, feature,
  segmentation, measurement, render, presentation, placement, analysis, catalogue, plate, route,
  and job stores expose read projections and semantic reducers rather than writable signals or
  generic closure mutation. Dropping/replacing a tab cancels its request scope.
- The shared `newvolim-api-contracts` crate owns method, path, named DTOs, response/error shape,
  access-policy operation, browser target construction, and route inventory. Server handlers return
  `CanonicalApiError`, which owns the shared `ApiProblem`; there is no response-rewriting
  middleware standing in for a typed error boundary.
- One immutable catalogue generation contains datasets, collections, plates, overlays, metadata,
  aliases, and its revision. Mutations persist before atomic installation. Job preview and
  admission share resolved bindings and actor-bound compatibility tokens.
- Render/cache identities are typed and authority-qualified, source plans include placement,
  panes carry explicit render-stream identities and retirement, label/content revisions are split
  from presentation revisions, progressive label/source loading shares scheduling policy, and plane
  geometry is centralized in `PlaneViewport`.
- `newvolim-cache` supplies the shared bounded LRU/claim/pin policy. Renderer backend order and
  semantic ownership live in the renderer planner and produce typed receipts. Stream registries,
  uploads, output reservations, and locks are bounded or durable as appropriate.
- Job definitions own compatibility, validation, execution, artifacts, cleanup, and result decode;
  the runner consumes that catalogue instead of maintaining parallel match trees. Retired render
  authorities are removed or explicitly versioned compatibility routes.
- Every non-generated production Rust file is below the 5,000-line ceiling enforced by
  `scripts/check_module_sizes.sh`.

Focused release verification at closure: server binaries and the native/WASM UI compile; the
server library test target compiles; API-contract tests pass 5/5 and cache-policy tests 3/3. The
correctness-oriented lint baseline, `git diff --check`, formatting, and the module-size guard pass.
This deliberately avoids an exhaustive test run, per the requested batched workflow.

Status: fresh audit of the 2026-10-31 tree. This document is additive to
`docs/audits/ROZT_CORRECTNESS_BY_DESIGN_AUDIT.md` and `docs/audits/ROZT_UNIFICATION_AUDIT.md`. It records current bypasses
found after the first implementation pass. The earlier status appendix overstates completion of
workspace isolation, atomic catalogue publication, endpoint enforcement, job-definition
unification, and render-planner ownership.

## Implementation checkpoint (2026-10-31)

The structural pass and the first correctness-by-design batch are now landed in commits
`23cf10b`, `f56a2d7`, and `5517884`:

- all non-generated production Rust sources are below the 5,000-line ceiling, enforced by
  `scripts/check_module_sizes.sh` and `scripts/verify_local.sh`;
- the six former oversized files were split into domain/owner modules, with representative
  extracted modules independently import-minimized by `rust-refactor`;
- P0.1 is closed: polling, review mutations, and proofreading commits carry a server-qualified
  `WorkspaceRequestIdentity`; stale lower revisions and late dataset-A responses cannot update
  dataset B;
- the immediate authority portion of P0.3 is closed: A -> B -> A connect attempts, render decodes,
  queued channel/settings writes, job sockets/projections, tab snapshots, and decoded caches are
  generation-gated or synchronously reset when server authority changes. The larger per-tab owner
  replacement in P0.4 remains open;
- P0.8 is closed: source-plan caching uses a typed key containing server/source identity, levels,
  visible layer order, and canonical placement while deliberately excluding client-only LUT
  presentation state;
- Palace pending-frame admission now belongs to `PendingJobs`; route code consumes the queue
  policy rather than owning its constants and a test-only free-function wrapper.

P0.2, P0.4-P0.7, and P0.9 remain open architectural work. The P1 findings remain a prioritized
backlog rather than implied completion. Native server/test compilation, UI native compilation,
WASM UI compilation, the production-size guard, and diff checks pass at this checkpoint.

Three parallel audits covered UI ownership, server/API/jobs/catalogue, and rendering/data paths. A
fourth examined `/home/mahogny/github/claude/rust_refactor` as the mechanical extraction tool.
Findings below require a semantic bypass, duplicate authority, or representable invalid state; file
size alone is not treated as an architecture finding.

## Structural constraint

Non-generated production source files should remain below **5,000 lines**. This is a ceiling, not a
target. Splits must follow ownership and dependency boundaries; arbitrary line ranges in include
files do not satisfy the goal. Add a CI check with a short explicit migration allowlist and generated
file markers.

| Current offender | Lines |
|---|---:|
| `crates/newvolim-ui/src/app.rs` | 25,565 |
| `crates/newvolim-server/src/main.rs` | 20,546 |
| `crates/newvolim-portable/src/routes.rs` | 11,113 |
| `crates/newvolim-server/src/feature_store.rs` | 8,899 |
| `crates/newvolim-portable/src/session.rs` | 7,976 |
| `crates/newvolim-server/src/job_store.rs` | 6,952 |

Mechanical extraction and semantic redesign must be separate changes. Move cohesive existing items
without behavior changes, verify, then privatize owners and change contracts/reducers.

## P0: current correctness risks

### 1. Review polling can write dataset A results into dataset B

The UI installs an unconditional three-second refresh loop (`app.rs:13383-13391`). Review and
segment-map requests capture one dataset, but completions mutate current global layer vectors by
name (`app.rs:7398-7515`) without `WorkspaceRequestIdentity`. Dataset B can therefore receive A's
review/revision when they share a layer name.

Target: workspace-owned `ReviewSync` keyed by
`{ WorkspaceIdentity, LayerId, content_revision }`. Every completion commits through that owner.
Prefer one revision manifest or pushed deltas over N+1 polling.

### 2. Workspace/store write boundaries are advisory

`DatasetWorkspace::dispatch` is described as the sole write boundary, but its `RwSignal`s are public
(`app/dataset_workspace.rs:10-108`). `app.rs` directly writes focus/time/zoom/crosshair at
`1548-1556`, `4746-4750`, `5150-5160`, and `11758-11760`. `AnnotationDomainStore` has the same
problem (`app/annotation_store.rs:16-54`).

Target: private write handles, read projections, and exhaustive command/reducer APIs. Bypassing the
owner must fail to compile. Reducers return typed/coalescible effects rather than making callers
remember cache invalidation and rerender side effects.

### 3. Tabs, resources, and caches lack one server-qualified identity

The root keeps display-name identity (`dataset`, `open_datasets`) beside canonical workspace
identity (`app.rs:1453-1454`). Tabs are cached by dataset name (`1979-2123`), as is
`DatasetResourcePool.current_by_dataset` (`1175`). Render caches live across `connect()`, which
replaces server origin without rebinding them (`app/render_store.rs:46`, `app.rs:1733`).

Use one authority:

```rust
DatasetAuthority {
    origin: ServerOrigin,
    dataset_id: DatasetId,
    publication: PublicationVersion,
    source_revision: SourceRevision,
}
DatasetTabId { authority: DatasetAuthority, tab_generation: NonZeroU64 }
```

All tab, request, resource, and cache keys derive from it. Initially replace the entire cache bundle
when server origin changes. Names and paths are presentation only.

### 4. Per-tab ownership is simulated by copying global state

`cache_active_tab` copies selected root state (`app.rs:1979-2013`), restoration assigns it back
(`2019-2065`), and close performs roughly 185 lines of resets (`2159-2344`). Omission is easy and
asynchronous lifecycles can outlive copied values.

Each tab must own one `DatasetWorkspace` containing navigation, feature, annotation, segmentation,
measurement, presentation, and pane-render stores. Switching swaps an owner handle; dropping it
cancels its request scope. The root never copies or resets domain internals.

### 5. Route contracts enforce only paths

`ContractRouterExt::contract_route<R>` ignores `R::METHOD`, extractors, response, and error types and
only calls `route(R::PATH, handler)` (`server/main.rs:82-92`). Multi-method registrations bypass the
marker, e.g. `LegacyDatasetsScanStatus` (`3075-3077`). The endpoint registry has 47 typed and 159
opaque entries; opaque routes use byte/map markers (`protocol/endpoint.rs:275-301`, `872-1032`).

One declaration must generate or type-check method, named path/query/body DTOs, response,
`ApiProblem`, Axum registration, browser client, access-policy operation, and inventory. Use one
contract per method and prohibit arbitrary production `MethodRouter` registration. Migrate write and
job routes first.

### 6. The live catalogue is not one atomic generation

`LiveCatalogSnapshot` omits collections, which remain separately owned (`server/main.rs:668-693`).
Rescan/publication update collections before installing the live snapshot (`11278-11365`,
`11536-11611`). Readers can observe new collections with old datasets.

Metadata has another gap: `refresh_catalog_entry` returns `()`, ignores update/install failures,
retains the old revision, and logs persistence failure (`4469-4489`). Replace/bulk-patch endpoints
can report success anyway (`4548-4635`, `4705-4710`).

Target: immutable `CatalogGeneration` owns datasets, collections/manifests, plates, overlays,
metadata index, aliases, and revision. `CatalogTransaction` constructs, persists, and atomically
installs it. Metadata mutation returns the committed revision or an error.

### 7. Job compatibility preview differs from admission

Most definition contracts use only `ChannelRequirement::Any`; compatibility checks cardinality,
existence/version, and limited topology, but not payload semantics, axes, named channels,
labels/tables, or resolved bindings (`job_store.rs:245-374`, `main.rs:7119-7231`). Unknown IDs can
fall back to inspect-dataset behavior (`main.rs:7094-7144`).

Each definition should own one `CompatibilityEvaluator` returning typed resolved bindings. Preview
produces a short-lived token over input publications and payload; admission consumes or recomputes
the exact result. Unknown IDs are errors.

### 8. The 2D source-plan cache omits placement and server authority

`SourcePlan` includes `voxel_to_world` (`residency/src/lib.rs:124`) and its recipe has canonical
placement (`protocol/scientific_wire.rs:306`), but browser `plan_key` omits placement, transforms,
and server origin (`ui/app.rs:19654-19680`). Placement edits can reuse stale transforms; a second
server with coincident IDs/revisions can reuse the first server's plan.

Use typed `SourcePlanKey { authority, timepoint, layers: Vec<SourceLayerKey> }`. Every layer key
contains immutable source identity, selected level, instance ID, visibility, channels, and canonical
placement. Construct key and recipe beside each other from the same typed inputs.

### 9. Multiple panes can supersede each other's chunk streams

`SourcePlaneChunksRequest` has generation and plane but no pane stream; `SceneChunksRequest` lacks a
stream identity (`protocol/lib.rs:1901`). Server `BatchKey` scopes 2D by source/channel/plane and 3D
with `stream: None` (`server/source_chunk_service.rs:33`). Same-plane or volume panes can cancel one
another.

Generate a typed `RenderStreamId` per pane/controller and carry it in all chunk requests. Server keys
include view scope, stream ID, and complete source identity. Pane close retires the stream.

## P1: reuse and invalid-state elimination

### 10. Job-definition behavior remains distributed

Descriptor policy, contracts, schema binding, validation, execution, artifacts, cleanup, and result
decode remain separate match trees (`job_store.rs:145-374`, `1720-1806`, `3628-3913`,
`4834-4945`, `5630-5821`). Inconsistent properties remain representable.

Create one static registry of typed handlers owning all those behaviors. Erase payloads to JSON once
at the persistence/plugin edge.

### 11. Feature state mixes scientific data, presentation, runtime, and selection

`LabelUiState`/`ObjectUiState` combine server summaries, display settings, async results, and
selection (`app.rs:903-1035`). Refresh rebuilds vectors and preserves by mutable name
(`7187-7368`, `24258-24342`). Split immutable `FeatureManifestSnapshot`, `LayerPresentation`, and
`LayerRuntime`, keyed by stable `LayerId`.

Replace boolean/string combinations with enums:

```rust
enum Label3dMode {
    Hidden,
    Filled,
    Surface { edge_policy: EdgePolicy, shaded: bool },
}
enum GateSpec { Histogram { x: ColumnId }, Scatter { x: ColumnId, y: ColumnId } }
```

### 12. Unkeyed UI lists lose local card state

Label/object/SAM cards commonly use `Vec::map(...).collect_view()` instead of keyed `<For>`
(`app.rs:24210-24342`). Local disclosure signals can be recreated by unrelated refreshes. Use stable
`LayerId` keys and a controlled shared `LayerCardShell`; disclosure/menu state belongs to keyed
presentation state.

### 13. Presentation mutations manually reproduce side effects

Label controls independently mutate vectors, bump feature/tile generations, clear caches, and
request volume renders in varying combinations (`app.rs:24261-24283`). Replace with
`FeatureCommand -> (FeatureState, EffectSet)`, naming content invalidation, plane redraw, volume
rebuild, marker refresh, and persistence. One executor coalesces effects latest-only.

### 14. Label content identity is coupled to presentation

Raw label URLs use global `feature_generation` (`app.rs:19427`, `20065`), which changes for
visibility, outline, isolate, gating, coloring, and other presentation changes (`24262`, `24317`).
Separate `LabelContentRevision`, `LabelPresentationRevision`, and `ObjectPresentationRevision`. Only
label-pixel or identity-map edits alter content identity.

### 15. Raw label loading is serial and blocks progressive presentation

Missing label tiles are awaited inside nested loops (`app.rs:20063`), while intensity chunks use
bounded first/bulk batches (`19967`). Extract a shared progressive scheduler policy: plan and claim
keys, fetch a bounded centre-first batch with limited unordered concurrency, present, then continue
bulk batches. Keep label/intensity decoding distinct.

### 16. Request/cache identity is stringly typed

Volume lifecycle and presentation identity are strings (`app/render_store.rs:16`). Frame,
source-plan, and plane identities serialize tuples/JSON, sometimes defaulting failures to empty
strings (`app.rs:10317`, `19384`, `19669`). Define typed `VolumePresentationKey`,
`PlaneDisplayKey`, `VolumeProfileKey`, and `SourcePlanKey` with `Eq + Hash`. Use validated finite or
`to_bits` wrappers for floats. Identity construction never defaults.

### 17. JSON-inside-JSON bypasses wire typing

`LabelTileQuery` and `ObjectOverlayRequest` contain typed values serialized into `Option<String>`
(`protocol/lib.rs:2887`, `2950`), requiring second-stage deserialization (`server/main.rs:12421`).
Use typed fields in request bodies. Legacy GETs need an explicitly versioned opaque codec or should
become POST; ordinary URL queries contain scalars only.

### 18. Plane geometry has several authorities

Tile reprojection/building, pane layout, objects, pointer conversion, wheel anchoring, hit testing,
and overlays repeat coordinate formulas (`app.rs:19576`, `19707`, `20379`, `20493`, `21443`,
`22597`). One immutable `PlaneViewport` must own voxel/screen conversion, visible bounds, scale bar,
tile projection, and hit radius for XY/XZ/YZ consumers.

### 19. Cache policy is reimplemented

Browser `ResourceCache`, residency `ChunkCache`, feature-store `BoundedLru`, and raw-label wrappers
repeat eviction, accounting, pins, in-flight ownership, and metrics. Extract a small
`newvolim-cache` crate with synchronization-independent bounded-LRU/pin policy and a single-flight
guard contract. Keep `Rc<RefCell>` and `Arc<Mutex>` adapters distinct.

`FetchClaim::complete(value)` should consume ownership; ordinary insertion without a claim is
private or explicitly a preload. Dropping a claim wakes waiters.

### 20. Renderer planning and overlay ownership overlap

Server `render_planner` and portable `SceneRoutePlan`/`RouteOverlayPlan` both choose backend and
composition (`server/render_planner.rs`, `portable/routes.rs:1684-1753`); server execution consults
both (`main.rs:2245`, `2321`). Move the full decision to one renderer-core `PlannedRender`.
Execution returns `ExecutedRenderReceipt` proving each semantic was consumed once.

### 21. Process-local durability and lifetime gaps remain

- Output reservations/launch locks are process-local (`job_store.rs:1310-1401`, `2518-2582`). Use
  durable exclusive reservation files/leases reconstructed during recovery.
- Upload manifests use weaker in-process locking/fixed-temp persistence (`upload_store.rs:16-20`,
  `118-160`, `208-223`). Reuse the durable document abstraction.
- `ChunkScheduler.latest` is never pruned (`source_chunk_service.rs:42-104`). Bind it to stream
  lifetime or bounded expiry.
- Incremental scan signatures cover immediate children, not arbitrary nested external rewrites
  (`main.rs:14597-14663`). Prefer writer generations; otherwise expose staleness and schedule full
  audits rather than claiming ordinary rescan is authoritative.

### 22. Characterize and remove legacy authorities

Candidates: v1/v2 job-definition endpoints, two job notification systems, JSON catalogue fallback
beside SQLite, PNG label compositing after raw-label WebGL migration, and old browser-scene/ray
endpoints. Add consumer telemetry if needed, then delete. Every compatibility path needs a named
owner, removal condition, and invariant test.

Confirmed misleading/dead UI candidates include `request_orthogonal()` (a no-op still called from
20+ sites), `LabelUiState::selection_variants`, `Session::any_image_visible`, and
`set_image_layer_translation`.

## Ownership-based extraction map

Names are provisional; ownership is mandatory.

### UI `app.rs`

- `app/mod.rs`: composition/context only, under 1,500 lines.
- `workspace/controller.rs`: authority-qualified open/close/tab/route lifecycle.
- `analysis/{controller,view}.rs`, `jobs/{controller,view}.rs`.
- `features/{manifest,presentation,reviews,gating,view}.rs`.
- `segmentation/{controller,mask_render,view}.rs`.
- `annotations/{controller,geometry,view}.rs`.
- `rendering/{identity,viewport,plane,plane_cache,volume_stream,browser_volume,overlays}.rs`.
- `viewer/{shell,ortho,volume,controls}.rs`.
- `presentation/{bookmarks,movies}.rs`.
- `catalog_page.rs`, `plates_page.rs`, `metadata_editor.rs`.
- `ui_controls/{channel,color,contrast,layer_card}.rs`.

### Server `main.rs`

Keep CLI/bootstrap/composition under 2,000 lines. Extract `CatalogService`, `RenderService`,
`DatasetApi`, `SegmentationApi`, `JobApi`, `TrackingApi`, and `PlateApi`. Endpoint modules are thin
adapters; router/bootstrap contains no domain implementation.

### Portable `routes.rs`

Extract `render/{payload,projection,slices,plan,demand,overlays}.rs`. The facade re-exports stable
entry points. `plan` is the single portable backend/composition authority.

### Portable `session.rs`

Extract `session/{model,open,chunks,cache,annotations}.rs`. `model` owns validated mutation;
`chunks` is the sole address/decode/assembly authority.

### Server `feature_store.rs`

Keep a small `FeatureStore` coordinator over `discovery`, `labels`, `objects`, `gates`, `review`, and
`tracking`. Inject one `DatasetFeatureSnapshot`; adapters do not rediscover roots or own parallel
caches.

### Server `job_store.rs`

Extract `DefinitionRegistry`, `JobAdmissionStore`, `JobRuntime`, and `ArtifactPublisher`. Only the
state machine mutates lifecycle; only registry handlers interpret definition IDs.

## Required additions to `rust_refactor`

The tool already has workspace discovery (`project.rs:14-52`), rust-analyzer definition/reference
lookup (`semantic.rs:29-124`), conflict-checked edit plans (`edits.rs:6-47,82-105`), JSON/dry-run,
format/check, and rollback. It lacks item moves, transactional file creation/deletion, and loads
rust-analyzer with proc macros disabled (`semantic.rs:46-63`), relevant to Leptos.

### `module-coupling-stats`

For a selected file, emit an item graph over top-level items and inherent-impl members. Edges record
resolved calls/references, shared types/traits, construction/ownership, fields/signals read or
written, route/handler/DTO relationships, and tests. Report item LOC, SCCs, dependency closures,
cross-cluster edges, multi-cluster mutable writes, hubs, possible contract modules, blockers, and
evidence for every edge. JSON/CSV is for review; suggested clusters under a line ceiling are not
treated as architecture decisions.

An approved TOML plan names destination modules and semantic `FILE:LINE:COLUMN` selections, never
raw line ranges.

### `extract-module`

`rust-refactor extract-module --spec split.toml --dry-run --format json` should:

1. move complete items with docs/attributes/cfg;
2. split inherent impls by selected methods/associated items, preserving generics/where clauses;
3. move trait impls whole or refuse;
4. create modules and update resolved imports/paths;
5. compute minimal `pub(super)`/`pub(in ...)` visibility and preserve public paths with re-exports;
6. verify every reference still resolves to the corresponding symbol;
7. refuse unresolved, macro-generated, or ambiguous moves;
8. detect location macros, relative includes, exported macros, and path-sensitive types;
9. report LOC, API/visibility changes, source hashes, file operations, warnings, and refusals.

Extend edit plans with transactional `FileOperation::{Create, Edit, Delete}`. Check source hashes
immediately before writing, use temporary+rename, and completely roll back failure.

Verification accepts repeatable profiles. ROZT needs native workspace/server checks and
`newvolim-ui` for `wasm32-unknown-unknown`. Proc-macro-aware analysis is desirable; compiler
verification is mandatory when Leptos expansion is unavailable.

Add `module-size-check --max-lines 5000` with generated markers and an explicit migration allowlist.

Tool implementation order:

1. transactional create/edit/delete with hashes;
2. direct-child free-item and whole-impl extraction with re-exports;
3. inherent-impl member splitting;
4. coupling statistics and reviewed multi-destination plans;
5. multi-profile verification and LOC CI.

An `extract-fragment --include` mode may be a temporary compile aid, but is not the final ownership
structure.

## Recommended implementation order

1. Authority-qualified workspace/cache identities and stale-review commits.
2. Private store writes and true per-tab owner lifetimes.
3. Enforced endpoint method/DTO contracts.
4. One committed catalogue/collection/metadata generation.
5. Unified job compatibility/admission and complete definition registry.
6. Correct source-plan identities and per-pane render stream IDs.
7. Typed presentation keys, label content revisions, and `PlaneViewport`.
8. Unified render planning/receipts and progressive label scheduling.
9. Durable reservations/uploads and bounded scheduler registries.
10. Remove characterized legacy paths.
11. Mechanically extract ownership modules with `rust_refactor`, then enforce the 5,000-line CI
    ceiling. Extraction can begin earlier once safe, but must not obscure authority changes.

## Priority invariant tests

- A review response from A cannot mutate B, including same-named layers.
- Close/reopen with a new publication rejects every old completion.
- Coincident IDs on two servers cannot share tabs or cached resources.
- Placement edits cannot reuse a previous-transform source plan.
- Same-plane and volume panes cannot supersede one another.
- Catalogue readers observe one generation including collections and metadata.
- Metadata writes cannot succeed without a newly installed catalogue revision.
- Route method, DTOs, response, and access policy derive from one declaration.
- Compatibility preview/admission resolve identical bindings or both reject.
- Two processes cannot reserve the same output.
- Dropped fetch claims wake waiters; unowned insertion is impossible.
- Label styling does not invalidate raw label content.
- Keyed layer-card disclosure survives background refresh.
- Every render semantic is consumed exactly once in a receipt.
