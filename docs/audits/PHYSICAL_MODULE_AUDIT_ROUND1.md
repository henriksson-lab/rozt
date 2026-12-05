# Physical module audit — round 1

Status: remediation active. This audit follows the first physical namespace and owner extraction
checkpoints. Passing the 2,500-line and architecture scripts is necessary but did not prove clean
ownership.

## P0

- [x] Break the portable render parent/child cycle. `newvolim-portable/src/routes/mod.rs` is now an
      explicit stable facade; contracts and algorithms have canonical render owners, internal
      children do not import the facade, and the former render SCC is empty.
- [x] Split `LocalSession` into owned `DatasetSourceState`, `LayerSceneState`,
      `AnnotationSceneState`, and `ChunkRuntime` (names may change after review). Move behavior onto
      those owners, retain only orchestration on `LocalSession`, and enforce one canonical inherent
      implementation owner.
- [x] Remove the remaining server-root application authority. Frame rendering, process render
      context, view-scope authority, and request limits now have explicit owners, and structural
      guards prevent their return to `newvolim-server/src/lib.rs`.
- [x] Give protocol contracts canonical owners. Move the remaining mixed root declarations into
      `common`, `coordinates`, `sources`, `labels`, `sam`, `objects`, `tracking`, and `render`;
      remove child-to-root imports and wildcard re-export chains.
      The root is a stable explicit export surface, internal imports use canonical owners, and the
      protocol module graph has zero cycles (down from an 11-module/135-reference SCC).

## P1

- [x] Split SAM HTTP adapters from preview, propagation, acceptance/publication, geometry, and mask
      codec application logic. Domain errors must not depend on Axum status types.
- [x] Break the I/O array/source cycle. Introduce a low-level dataset-read port, move raw V3
      decoding/layout to the array owner, separate source model/registry/provider adapters, and
      remove wildcard facades.
      The provider-neutral bounded `DatasetReadPort`, asset records/errors, provider ID, and
      allocation limits live below both families. Raw V3 schema/decoding is owned by
      `array/{schema,raw_v3}.rs` and consumes only that port. Source model, opening registry,
      provider catalogue, and transport adapters are physically separate, wildcard facades are
      gone, and the all-feature coupling report contains no `newvolim-io` SCC.
- [x] Replace scattered `JobStore` implementations with repository, recovery, execution, cleanup,
      and publication collaborators. Keep one canonical composition implementation.
      `JobRepository` owns durable records, drafts, batches, query/log/artifact access, locking, and
      projections; execution, recovery, cleanup, publication, and output publication have dedicated
      collaborators. Only canonical `store.rs` declares `impl JobStore`.
- [x] Replace scattered `FeatureStore` implementations with label, tracking, segment-map, and query
      collaborators. Keep one canonical composition implementation. `FeatureStore` now composes
      four explicit owners (`FeatureCatalog`, `LabelFeatureStore`, `TrackingFeatureStore`, and
      `ObjectQueryStore`); label, tracking, and segment-map operations are reached through typed
      borrowed services, while review/gate lifetime remains owned by `ReviewGateStore`. Only
      `features/store.rs` declares an inherent `FeatureStore` implementation, enforced by the
      architecture guard.
- [x] Move job compatibility, batch admission, and operation use cases out of `jobs/routes` into
      application services returning typed domain errors.
- [x] Move catalog rescan, publication-change processing, restore, and snapshot persistence out of
      route adapters. Pass a narrow catalog context rather than full `AppState`.
- [x] Review `FrameJob` and `RenderedFrame` field clusters. `FrameJob` now composes
      `FrameAdmission`, `FrameSceneAuthority`, and `FrameRenderRequest`; `RenderedFrame` composes
      payload, object-count, and telemetry owners. Callers construct and consume these typed
      groups instead of maintaining parallel request and result fields.

## P2

- [x] Split residency point rasterization into mask, segment, marker, composite, and shared-math
      owners; break camera-parent cycles.
- [x] Delete stale empty directories left by completed moves.
- [x] Normalize the one-child annotation store family by either making it a real owner directory or
      flattening it. The store is now the real `annotation_store/mod.rs` owner beside its AnnData
      adapter.
- [x] Remove server proxy re-exports of protocol contracts and child services; migrate consumers to
      canonical paths and tighten visibility.

## Guardrails to add

- [x] SCC/dependency-direction checks for canonical module families.
- [x] Parent-import prohibitions for child implementations.
- [x] Scattered-inherent-implementation allowlists and canonical-owner checks for `LocalSession`,
      `JobStore`, and `FeatureStore`.
- [x] Internal facade/re-export-chain checks.
- [x] A restricted server crate-root item/import policy.

## UI findings

- [x] Fix `RawLabelTileKey` to contain the full `DatasetAuthority`, including `source_id`, and add a
      cross-source collision regression while preserving the shared aggregate cache.
- [x] Migrate annotation, SAM, measurement, movie, tracking, and render requests from raw Session
      identity/admission calls to `DatasetRequestContext` plus narrow owner/effect handles. Add a
      corresponding connection/origin request context for non-dataset jobs.
- [x] Break the UI's 61-module dependency cycle. Pure plane/annotation/SAM helpers no longer create
      application-to-view dependencies, and a guard enforces that direction. Continue replacing
      broad `app`-prelude imports with canonical owners and enforce
      `core/domain <- services <- application <- view`.
- [x] Remove direct HTTP/request lifecycle ownership from presentation modules. Views emit typed
      commands and consume projections; controllers own admission, cancellation, and transport.
- [x] Semantically decompose `OrthoPane` into gesture state, projection, tile surface, and overlay
      composition without duplicating or partitioning shared cache owners.
- [x] Semantically decompose `JobsPage` into typed draft owners/components, one launch coordinator,
      and a job-detail projection; eliminate its 62 unrelated local signals.
- [x] Split `MeasurementDomainStore`, `RenderStore`, and UI `JobStore` by domain state, request/
      transport lifecycle, presentation cache, DOM handles, and GPU resource ownership.
      `MeasurementDomainStore` and `RenderStore` are decomposed into real typed owners; the shared
      chunk cache remains explicitly shared. UI `JobStore` now has domain/projection, request
      lifecycle, and presentation owners with four explicit cross-owner coordinators.
- [x] Continue moving feature request/mutation workflows off Session while retaining dataset/tab
      lifecycle and genuine cross-capability coordination.
- [x] Complete typed shell ownership for notice, busy, layout, status, and error; remove raw writable
      shell signals from feature code.
- [x] Remove UI compatibility/re-export facades and API child-to-root backreferences; import
      canonical owners directly.
- [x] Tighten Session and resource visibility and replace broad callable surfaces with typed command
      ports.
- [x] Remove residual empty/one-child directories and co-locate `PlateDisplayKey` conversion with
      its owner.

Round two must rerun independent audits after these items are fixed; it is not a reclassification of
this list. Every actionable finding is fixed or explicitly justified before the main reorganization
plan can be marked complete.

## Server post-root audit

Removing the crate-root dependency prelude and reaching a zero-SCC module graph exposed remaining
physical ownership defects. These are completion blockers even while the boundary guards pass:

- [x] Move socket generation/cancellation, retained-scene caching, refinement state, and scheduling
      out of `render/routes.rs` into one canonical render socket/refinement application owner.
- [x] Move catalogue generation mutation, persistence, and metadata commands out of
      `catalog/routes.rs`, `collection_routes.rs`, and `dataset/metadata.rs`; route modules should
      adapt typed commands and errors only. Catalogue and collection routes now use typed
      `CatalogService` commands; the remaining dataset-metadata application work is tracked by the
      dedicated mixed-dataset-module item below.
- [x] Split `AppState` and `config.rs` so startup configuration, live catalogue state, persisted
      catalogue models, and checkpoint-digest records have canonical owners rather than one service
      locator/model bag.
- [x] Finish decomposing `FeatureStore`: object query, review/gate, trash, export, labels, and
      tracking must be explicit collaborators with narrow render/SAM read projections.
- [x] Finish the physical `JobStore` split into definitions, repository, scheduling/execution,
      publication, and leases. `JobCoordinator` is the used orchestration owner and
      `DatasetLeaseGuard` remains private to the canonical admission/execution boundary; neither is
      proxy-exported through the store.
- [x] Split mixed `dataset/{annotations,image_group,scene,proofreading,metadata}.rs` and
      `vessel_tracing.rs` route/application files into typed services and transport adapters.
- [x] Resolve ambiguous parallel namespaces (`image_group`, `tracking`, collections, views,
      vessel tracing, feature store, and job store) so each internal type has one discoverable
      physical owner.
- [x] Split the remaining `render/model.rs` dispatcher/socket/frame/encoding type bag into the
      owners that implement those lifecycles.

Intentional surfaces are not findings: `pub use bootstrap::run`, the public jobs plug-in/runner
surface, job-definition macros, and test-only fixture exports remain reviewed stable APIs.

## UI post-transport audit

The transport relocation, canonical Session impl location, application-to-view boundary, and UI
ownership tests are complete, but those structural facts do not yet prove Session ownership is
cohesive. The post-remediation audit found these remaining blockers:

- [x] Extract the jobs refresh/admission, WebSocket generation/reconnect/projection, submission,
      diagnostics/log, action, and cleanup lifecycle from `application/session/jobs.rs` into the
      typed job application owners that already own job state.
- [x] Split `application/session/render.rs` into canonical scene-settings, frame-socket, browser
      scene/chunk/projection, binary presentation/admission, clipboard, interaction-policy, and
      image-display mutation owners; Session should coordinate them rather than run each state
      machine.
- [x] Extract independently revisioned tracking, movie/bookmark/share, and proofreading request
      lifecycles from their Session impl files into typed controllers, retaining cross-feature
      selection and workspace effects as Session coordination.
- [x] Break the remaining 42-module services/features/session SCC by moving shared state models out
      of presentation feature modules and making stores/domain owners independent of their UI
      consumers. Move the HTTP-backed `core/image_group.rs` component to presentation behind a
      typed controller.
- [x] Reduce `application/session/mod.rs` from a writable-signal composition bag: move retained
      lifecycle/navigation implementation to named modules and expose read projections plus typed
      commands rather than broad writers.
- [x] Remove the remaining internal UI re-export facades (`features/mod.rs`, `core/mod.rs`,
      `view/mod.rs`, sidebar and raw-plane forwards), and normalize the mixed
      `raw_plane_components.rs` plus one-child directory into one canonical presentation owner.

Legitimate retained Session work includes open/activate/close lifecycle and scene coordination
across several resource owners; these should not be replaced by controllers which merely forward
back to Session.

## Scene and annotation-domain ownership

`newvolim-scene` remains justified as the GPU- and storage-independent scene model used by the
portable session and renderers. Its physical contents now match that role:

- [x] Rename the internally used vector-annotation domain out of the misleading `qupath` namespace.
      Preserve its serialized representation exactly, but make QuPath one interchange adapter rather
      than the name and apparent owner of ROZT's annotation model.
- [x] Move the QuPath GeoJSON reader/writer out of the scene core and behind an explicit server-side
      interchange adapter boundary. The scene crate must not own filesystem/interchange dialects.
- [x] Treat typed graph annotations as a generic annotation capability: topology, validation,
      projection, and fixed-endpoint path editing must not be vessel-specific. Keep only actual
      vessel extraction/fitting workflows under vessel names.
- [x] Establish one exhaustive annotation-to-render projection boundary. Annotation kinds own
      conversion into common world and slice primitives; 2D/3D renderers consume only those
      primitives and must not branch on semantic annotation variants. Add an architecture guard so
      a new kind cannot be integrated into only one renderer through an ad hoc conditional. The
      renderer now retains one immutable flat primitive batch plus source spans for each annotation
      revision; dense labels and masks remain volume/texture inputs.
- [x] Remove the remaining compatibility staging expansion that creates one scene annotation per
      graph path before the flat render batch is built. Graph projection feeds the single batch
      builder directly, preserving source-ID spans, CPU picking, immutable cached batches, and the
      shared renderer path.
- [x] Split the scene crate's large root model into cohesive scene, layer, channel, transform,
      annotation-projection, and error owners, with a reviewed small stable public API. Do not create
      another tiny crate merely to move files; use substantial namespaces and preserve wire and
      persisted schemas.

The graph representation is intentionally useful beyond vessels. A vessel is one producer and
consumer of a general graph annotation, not the type's architectural owner.

## Final audit round 1 findings

The first clean-room post-refactor audit found no blocker and confirmed zero module cycles, but
identified these completion items:

- [x] Carry the reusable annotation projection buffer through the real native/Palace frame hot
      path. Remove its per-frame opacity map and intermediate record allocation.
- [x] Make persisted annotations and primitive spans valid by construction: validate opacity and
      geometry during construction/deserialization and keep batch ranges opaque and bounds-safe.
- [x] Remove the public allocation-heavy annotation compatibility surface and replace render's
      wildcard root export with an explicit reviewed API.
- [x] Resolve remaining parallel server namespaces for image groups, tracking, collections, and
      views so each family has one discoverable owner.
- [x] Split `annotation_store/mod.rs` into layer/document, binding cache, persistence, ROI, and one
      small store composition owner.

## Final audit round 2 findings

The second independent audit again found zero cycles and no presentation-owned HTTP, but found
remaining authority and correctness gaps:

- [x] Return read-only UI controller projections and route every mutation through typed commands;
      controllers must receive narrow stores/effects rather than retaining `Session`.
- [x] Version lineage navigation and finish moving direct feature request lifecycles into their
      typed controllers.
- [x] Make identity dependencies read-only by type and clear stale authentication when a new
      authentication attempt starts.
- [x] Give object-table content revisioning a canonical authority that hashes/version-pins actual
      table content, not only `zarr.json`.
- [x] Replace broad server `AppState` handler authority with narrow route-family substates.
- [x] Split the `views` grab bag into auth, models, movies/saved views, and annotation-snapshot
      owners; move collection crop computation into a typed application service.
- [x] Recycle the final Palace annotation packet allocation, validate tracking IDs exactly and
      reject duplicate detections, and replace the 22-argument `JobStore` constructor with typed
      configuration.
- [x] Replace remaining render root wildcard exports with an explicit reviewed API.

## Final audit round 3 findings

- [x] Version model alias/archive mutations against the active connection and latest mutation.
- [x] Move vessel tracing into a dataset-request-admitted controller.
- [x] Remove the last `Session` capture from instance-overlay rendering and keep request authority
      out of tracking/surface presentation.
- [x] Make raw-plane error and job-auth projections read-only; retain job auth only for the socket
      reconnect path that actually consumes it.

## Final workspace layout audit

- [x] Split the mixed protocol scientific DTO file into canonical render, dataset, annotation,
      feature/gating, segment, tracking, and plate owners without changing schemas.
- [x] Split WGPU frame execution from CLI/source/output plumbing and split desktop Tauri commands
      by concern.
- [x] Consolidate the remaining scattered annotation/session-state impl blocks under their owners.
- [x] Remove the UI crate-wide label-map alias/wildcard compatibility export.

## Final clean-room audit closure

All actionable findings from the final independent UI, server/render, and workspace/tool audits
were fixed and the affected audit was repeated to a clean result:

- [x] Keep the optional label identity graph behind its feature in the minimal WASM build.
- [x] Make desktop and WGPU ownership one-way: the binary owns source/CLI/output plumbing and the
      library owns only the in-memory renderer API; narrow mechanically copied desktop imports.
- [x] Replace the job-resolution dependency bundle and `Deref` authority chains with private,
      query-only resolution capabilities and exact typed application capabilities.
- [x] Pin replacement draft inputs before compatibility resolution and persistence, with a focused
      publication-version regression test.
- [x] Move durable upload operations out of HTTP routes into typed application commands and guard
      the route boundary against persistence orchestration.
- [x] Keep render admission/socket errors transport-neutral and map them to HTTP only in routes.
- [x] Keep portable render imports canonical and allocation-heavy annotation compatibility helpers
      test-only.
- [x] Repair all release test-compilation regressions exposed by the stricter module boundaries.
- [x] Make `rust_refactor` CI and executable documentation consistently release-only.

Final evidence: `cargo check --release --workspace --all-targets` passed; native UI, default WASM,
minimal WASM, default server, and minimal server release checks passed; UI tests passed 96/96;
server, portable, and scene release test targets compiled; the draft pinning regression passed;
architecture, ownership, physical-layout, module-size, cycle, and diff guards passed. The final
module graph contains 674 modules and 1,682 edges with zero cyclic components, and no production
file exceeds 5,000 lines. The unrestricted all-features build still requires an installed CUDA
`nvcc`; that is an optional toolchain dependency, not a source or organization defect.

## Rendering/data-path correctness follow-up

The parallel data-path audit found additional ownership defects that must be fixed before round two:

- [x] Replace serialized source-plan/display/volume cache keys with typed identities containing
      server origin, complete dataset/source authority, placement, level, timepoint, and pane stream.
      `SourcePlanKey`, `PlaneDisplayKey`, and `VolumePresentationKey` are typed; source plans include
      placement bits and authority, while volume owners use a unique authority-scoped workspace.
- [x] Namespace resource pools, tab workspace snapshots, and render caches by server origin and
      dataset authority; an origin change must atomically retire the old authority's resources.
      `DatasetAuthority`, `DatasetTabKey`, and `DatasetResourcePool::current_by_authority` now own
      that invariant, and shared raw caches carry the complete authority in every key.
- [x] Make raw-label loading progressive and bounded: plan, claim, fetch center-first concurrently,
      present a first batch, then continue bulk work.
      Intensity and label tiles now share `ProgressivePlaneFetchPolicy`; labels are planned and
      priority-sorted before bounded four-way fetches, then assembled from whatever is resident.
- [x] Split label content, label presentation, and object presentation revisions so style changes
      cannot invalidate immutable raw label IDs.
- [x] Carry a typed per-pane `RenderStreamId` through 2D and 3D chunk requests and server batch
      supersession keys.
- [x] Replace JSON-inside-JSON label/object query fields with typed body contracts or an explicitly
      versioned legacy query codec.
      MessagePack/body contracts now carry typed gates directly; retained GET queries use the
      strict `QueryValueV1<T>` codec rather than unvalidated strings.
- [x] Establish one immutable `PlaneViewport` authority for projection, inverse projection, visible
      bounds, scale bars, tile placement, and input hit radii across XY/XZ/YZ.
- [x] Consolidate bounded-LRU and single-flight policy into a reusable synchronization-independent
      cache core with separate browser/server adapters.
      `newvolim-cache::BoundedCachePolicy` is shared by residency, browser resources, server
      feature caches, and dataset-resource pooling; threading adapters remain local.
- [x] Remove unused legacy PNG-label, complete browser-scene, and ray endpoints after confirming
      that no external consumer depends on them.
- [x] Unify server and portable render planning into one typed plan/receipt authority.
      `newvolim-render::planner::{PlannedRender, ExecutedRenderReceipt}` is the shared authority.
- [x] Bound and retire source-chunk scheduler generation entries by connection/stream lifecycle.
      The scheduler keys by client and typed stream, tracks active leases/retirement, and applies a
      4,096-entry bound plus five-minute inactivity expiry.
