# Physical module audit — round 1

Status: remediation active. This audit follows the first physical namespace and owner extraction
checkpoints. Passing the 2,500-line and architecture scripts is necessary but did not prove clean
ownership.

## P0

- [ ] Break the portable render parent/child cycle. `newvolim-portable/src/routes/mod.rs` remains a
      type bag, algorithm owner, and forwarding facade for `routes/render/*`. Move contracts to a
      canonical render model, move algorithms to child services, migrate callers to canonical
      paths, and forbid render children from importing their parent facade.
- [ ] Split `LocalSession` into owned `DatasetSourceState`, `LayerSceneState`,
      `AnnotationSceneState`, and `ChunkRuntime` (names may change after review). Move behavior onto
      those owners, retain only orchestration on `LocalSession`, and enforce one canonical inherent
      implementation owner.
- [ ] Remove the remaining server-root application authority. Move frame rendering, global render
      state, session/view-scope authority, constants, and helpers from `newvolim-server/src/lib.rs`
      to explicit render/application owners. Restrict root contents and imports structurally.
- [ ] Give protocol contracts canonical owners. Move the remaining mixed root declarations into
      `common`, `coordinates`, `sources`, `labels`, `sam`, `objects`, `tracking`, and `render`;
      remove child-to-root imports and wildcard re-export chains.

## P1

- [ ] Split SAM HTTP adapters from preview, propagation, acceptance/publication, geometry, and mask
      codec application logic. Domain errors must not depend on Axum status types.
- [ ] Break the I/O array/source cycle. Introduce a low-level dataset-read port, move raw V3
      decoding/layout to the array owner, separate source model/registry/provider adapters, and
      remove wildcard facades.
- [ ] Replace scattered `JobStore` implementations with repository, recovery, execution, cleanup,
      and publication collaborators. Keep one canonical composition implementation.
- [ ] Replace scattered `FeatureStore` implementations with label, tracking, segment-map, and query
      collaborators. Keep one canonical composition implementation.
- [ ] Move job compatibility, batch admission, and operation use cases out of `jobs/routes` into
      application services returning typed domain errors.
- [ ] Move catalog rescan, publication-change processing, restore, and snapshot persistence out of
      route adapters. Pass a narrow catalog context rather than full `AppState`.
- [ ] Review `FrameJob` and `RenderedFrame` field clusters. Extract request/scene authorities and
      payload/telemetry substructures where they prevent inconsistent states.

## P2

- [ ] Split residency point rasterization into mask, segment, marker, composite, and shared-math
      owners; break camera-parent cycles.
- [ ] Delete stale empty directories left by completed moves.
- [ ] Normalize the one-child annotation store family by either making it a real owner directory or
      flattening it.
- [ ] Remove server proxy re-exports of protocol contracts and child services; migrate consumers to
      canonical paths and tighten visibility.

## Guardrails to add

- [ ] SCC/dependency-direction checks for canonical module families.
- [ ] Parent-import prohibitions for child implementations.
- [ ] Scattered-inherent-implementation allowlists and canonical-owner checks for `LocalSession`,
      `JobStore`, and `FeatureStore`.
- [ ] Internal facade/re-export-chain checks.
- [ ] A restricted server crate-root item/import policy.

Round two must rerun independent audits after these items are fixed; it is not a reclassification of
this list. Every actionable finding is fixed or explicitly justified before the main reorganization
plan can be marked complete.
