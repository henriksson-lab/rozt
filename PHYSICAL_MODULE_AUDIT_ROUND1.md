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
- [ ] Give protocol contracts canonical owners. Move the remaining mixed root declarations into
      `common`, `coordinates`, `sources`, `labels`, `sam`, `objects`, `tracking`, and `render`;
      remove child-to-root imports and wildcard re-export chains.
      Progress: problem/query, axis vectors, immutable source authority, and landmark/picking
      contracts now have canonical owners; protocol SCC references fell from 135 to 120.

## P1

- [x] Split SAM HTTP adapters from preview, propagation, acceptance/publication, geometry, and mask
      codec application logic. Domain errors must not depend on Axum status types.
- [ ] Break the I/O array/source cycle. Introduce a low-level dataset-read port, move raw V3
      decoding/layout to the array owner, separate source model/registry/provider adapters, and
      remove wildcard facades.
      Progress: the provider-neutral bounded `DatasetReadPort`, asset records/errors, provider ID,
      and allocation limits now live below both families; array decoding no longer depends on
      source construction. Raw V3 decoding and facade cleanup remain.
- [ ] Replace scattered `JobStore` implementations with repository, recovery, execution, cleanup,
      and publication collaborators. Keep one canonical composition implementation.
      Progress: `JobRepository` now owns durable records, locking, and projections; `JobExecution`
      owns all six execution operations; `JobRecovery` owns recovery and reconciliation. Cleanup
      and publication remain.
- [ ] Replace scattered `FeatureStore` implementations with label, tracking, segment-map, and query
      collaborators. Keep one canonical composition implementation.
- [x] Move job compatibility, batch admission, and operation use cases out of `jobs/routes` into
      application services returning typed domain errors.
- [x] Move catalog rescan, publication-change processing, restore, and snapshot persistence out of
      route adapters. Pass a narrow catalog context rather than full `AppState`.
- [ ] Review `FrameJob` and `RenderedFrame` field clusters. Extract request/scene authorities and
      payload/telemetry substructures where they prevent inconsistent states.

## P2

- [ ] Split residency point rasterization into mask, segment, marker, composite, and shared-math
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
- [ ] Split `MeasurementDomainStore`, `RenderStore`, and UI `JobStore` by domain state, request/
      transport lifecycle, presentation cache, DOM handles, and GPU resource ownership.
      Progress: `MeasurementDomainStore` and `RenderStore` are decomposed into real typed owners;
      the shared chunk cache remains explicitly shared. UI `JobStore` remains.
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
