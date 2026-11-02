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
- [ ] Remove server proxy re-exports of protocol contracts and child services; migrate consumers to
      canonical paths and tighten visibility.

## Guardrails to add

- [ ] SCC/dependency-direction checks for canonical module families.
- [ ] Parent-import prohibitions for child implementations.
- [ ] Scattered-inherent-implementation allowlists and canonical-owner checks for `LocalSession`,
      `JobStore`, and `FeatureStore`.
- [ ] Internal facade/re-export-chain checks.
- [ ] A restricted server crate-root item/import policy.

## UI findings

- [x] Fix `RawLabelTileKey` to contain the full `DatasetAuthority`, including `source_id`, and add a
      cross-source collision regression while preserving the shared aggregate cache.
- [ ] Migrate annotation, SAM, measurement, movie, tracking, and render requests from raw Session
      identity/admission calls to `DatasetRequestContext` plus narrow owner/effect handles. Add a
      corresponding connection/origin request context for non-dataset jobs.
- [ ] Break the UI's 61-module dependency cycle. Pure plane/annotation/SAM helpers no longer create
      application-to-view dependencies, and a guard enforces that direction. Continue replacing
      broad `app`-prelude imports with canonical owners and enforce
      `core/domain <- services <- application <- view`.
- [ ] Remove direct HTTP/request lifecycle ownership from presentation modules. Views emit typed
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
- [ ] Continue moving feature request/mutation workflows off Session while retaining dataset/tab
      lifecycle and genuine cross-capability coordination.
- [ ] Complete typed shell ownership for notice, busy, layout, status, and error; remove raw writable
      shell signals from feature code.
- [ ] Remove UI compatibility/re-export facades and API child-to-root backreferences; import
      canonical owners directly.
- [ ] Tighten Session and resource visibility and replace broad callable surfaces with typed command
      ports.
- [ ] Remove residual empty/one-child directories and co-locate `PlateDisplayKey` conversion with
      its owner.

Round two must rerun independent audits after these items are fixed; it is not a reclassification of
this list. Every actionable finding is fixed or explicitly justified before the main reorganization
plan can be marked complete.

## Server post-root audit

Removing the crate-root dependency prelude and reaching a zero-SCC module graph exposed remaining
physical ownership defects. These are completion blockers even while the boundary guards pass:

- [ ] Move socket generation/cancellation, retained-scene caching, refinement state, and scheduling
      out of `render/routes.rs` into one canonical render socket/refinement application owner.
- [ ] Move catalogue generation mutation, persistence, and metadata commands out of
      `catalog/routes.rs`, `collection_routes.rs`, and `dataset/metadata.rs`; route modules should
      adapt typed commands and errors only.
- [ ] Split `AppState` and `config.rs` so startup configuration, live catalogue state, persisted
      catalogue models, and checkpoint-digest records have canonical owners rather than one service
      locator/model bag.
- [ ] Finish decomposing `FeatureStore`: object query, review/gate, trash, export, labels, and
      tracking must be explicit collaborators with narrow render/SAM read projections.
- [ ] Finish the physical `JobStore` split into definitions, repository, scheduling/execution,
      publication, and leases; remove the unused `JobCoordinator` and `DatasetLeaseGuard` proxy
      exports.
- [ ] Split mixed `dataset/{annotations,image_group,scene,proofreading,metadata}.rs` and
      `vessel_tracing.rs` route/application files into typed services and transport adapters.
- [ ] Resolve ambiguous parallel namespaces (`image_group`, `tracking`, collections, views,
      vessel tracing, feature store, and job store) so each internal type has one discoverable
      physical owner.
- [ ] Split the remaining `render/model.rs` dispatcher/socket/frame/encoding type bag into the
      owners that implement those lifecycles.

Intentional surfaces are not findings: `pub use bootstrap::run`, the public jobs plug-in/runner
surface, job-definition macros, and test-only fixture exports remain reviewed stable APIs.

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
