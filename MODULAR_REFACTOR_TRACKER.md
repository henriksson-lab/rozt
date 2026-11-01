# ROZT modular refactor tracker

This ledger tracks the implementation of `MODULAR_CAPABILITY_ARCHITECTURE.md`. A phase is complete
only after its release-profile verification gate passes. Mechanical moves and semantic changes are
kept in separate batches wherever practical.

## Phase A — close post-remediation correctness audit

- [x] U1: connection-qualified dataset request authority and reconnect rotation.
- [x] U2: latest-only feature, annotation, and peer-source resource lifecycles.
- [x] U3: ordered/revisioned annotation writes and snapshot-safe dirty clearing.
- [x] U4: authority-owned shared dataset resources for main and analysis panes.
- [x] S1: one durable clear coordinator spanning intent and audit tombstones.
- [x] S2: complete publication identity-set collision proof.
- [x] S3: durable live terminalization retry ownership.
- [x] S4: journaled, fsynced catalogue moves with post-commit reconciliation.
- [x] S5: rollback-safe anonymous view capability issuance.
- [x] S6: byte-stable non-UTF8 catalogue identity or explicit partial-scan failure.
- [x] S7: transactional, verified auth schema migration.
- [x] R1: bounded binary/text WebSocket messages and semantic scene limits.
- [x] R2: explicit superseded-render cancellation through queue ownership.
- [x] R3: typed POST plan bodies with stable request identity.

R1–R3 evidence (2026-11-01): `receive_ws` rejects oversized text and binary messages before
decoding; scene collections use allocation-bounded deserializers plus whole-scene validation.
Socket replacement aborts and awaits its waiter, then sends `CancelPending` before spawning the
successor, with a focused per-session queue test. Portable scene/source plans use typed POST bodies
whose canonical SHA-256 identity is validated and returned as ETag. Protocol release tests pass
(62 library tests, 3 converter tests), as do the focused oversized-scene, common WebSocket-ceiling,
and pending-render cancellation tests. The complete UI release suite passes (54 tests), together
with native server and WASM UI release checks.

S1–S7 evidence (2026-11-01): clear operations share one durable ID across Prepared intent and one
SQLite tombstone transaction, with live/startup resume and no compensating audit deletion;
publication validates complete image/overlay identity maps before mutation; backend exit paths hand
terminal projection to a live retry owner; catalogue moves use byte-exact journals, confined
renames, parent fsyncs, startup completion, and live post-commit reconciliation; anonymous bootstrap
performs all fallible metadata reads before capability issuance; catalogue identities percent-encode
OS-name bytes and partial scans surface source errors; auth migration is inspected, transactional,
and verified. The isolated `cargo check --release -p newvolim-server` passed. Seven focused release
tests passed: prepared-clear crash handling, nested publication collision rejection, terminal retry
ownership, move-journal recovery, anonymous issuance rollback, non-UTF8/partial scan behavior, and
legacy auth migration.

U1–U4 evidence (2026-11-01): request identity includes the connection epoch and reconnect rotates
every retained owner scope/render client. Feature, annotation, and peer manifests use the owner's
shared latest-only `ResourceLifecycle`. Annotation writes share one ordered lane per layer, with
revision-conditional dirty clearing and authority-guarded completion. Main and analysis panes lease
decoded source/label/plan caches from one bounded complete-authority pool; analysis owns an
independent cancellation token, stream, generation, and authority-derived tab ID. Focused
invariants: `reconnect_rejects_prior_epoch_even_for_same_origin`,
`stale_generation_or_semantic_key_cannot_present`,
`writes_to_one_layer_share_exactly_one_ordering_lane`,
`save_cannot_clear_an_edit_made_after_its_snapshot`, and
`main_and_analysis_get_the_same_authority_cache_handles`.

Gate:

- [x] Native server/UI release checks pass.
- [x] WASM UI release check passes.
- [ ] Focused crash/race/authority tests pass.
- [ ] Actionable lint, formatting, diff, and module-size checks pass.

## Phase B — mechanical ownership modules

- [ ] Record baseline crate/module LOC, coupling, visibility, and public-surface reports.
- [ ] Split `newvolim-io` into metadata, source providers, arrays, transforms, timeline, pyramid.
- [ ] Split `newvolim-render` into composition, contracts, packets, annotations, planner.
- [ ] Split WGPU implementation into a real library and thin binary.
- [ ] Split portable session ownership into source opening, chunks, layers, annotations, cache,
  renderer context.
- [ ] Split server job repository/coordinator/publication/cleanup and per-definition modules.
- [ ] Reorganize UI into core/view/services/features without semantic changes.
- [ ] Remove empty/remnant directories and collapse genuinely trivial forwarding directories.
- [ ] Every production Rust file remains below 5,000 lines; aim below 2,500 for active modules.

Gate:

- [ ] Every move was performed transactionally by `rust_refactor` or documented as unsupported.
- [ ] Directly affected crates pass release checks after each batch.
- [ ] Native and WASM phase-gate builds pass.

## Phase C — canonical static capability registries

- [ ] UI workspace/ribbon/pane/tool/job-form registry is the sole composition authority.
- [ ] Job plugin registry is the sole definition/dispatch authority.
- [ ] Compute backend registry is the sole backend factory authority.
- [ ] Dataset source registry is the sole source-provider authority.
- [ ] Renderer registry is the sole selection/execution authority.
- [ ] Overlay registry is the sole overlay discovery/composition authority.
- [ ] Registry ID/version uniqueness and advertised/dispatch parity tests pass.

## Phase D — GUI-independent services and shared resources

- [ ] Dataset domain models and operations compile without Leptos.
- [ ] Plane loading/cache/retry state machine is a headless service.
- [ ] Scene mutation/render request state machine is a headless service.
- [ ] Annotation/label/measurement/tracking operations are headless services.
- [ ] Job/catalogue/publication/cleanup operations expose narrow application services.
- [ ] Leptos components only project snapshots and emit typed commands.
- [ ] Resource pools are keyed by complete authority and shared safely across panes/tabs.
- [ ] Closing/replacing one pane cannot cancel another pane's leased resource.

## Phase E — feature gates and unavailable capabilities

- [ ] Features select UI capabilities and heavy dependencies.
- [ ] Features select job plugins and compute backends.
- [ ] Features select source providers, renderers, and overlays.
- [ ] Persisted missing plugins project as inspectable `UnavailableCapability` values.
- [ ] Minimal local, default, all-feature, and selected single-capability release builds pass.
- [ ] Browser-compatible minimal/default/all-feature WASM builds pass.

## Phase F — remove compatibility scaffolding

- [ ] Old hardcoded match/dispatch paths are removed.
- [ ] Temporary re-exports and broadened visibility are removed or explicitly justified.
- [ ] Duplicate state authorities and legacy fallbacks are removed.
- [ ] Minimal visibility and coupling reports pass the final policy.
- [ ] Documentation describes capability ownership and extension workflow.

## Final verification

- [ ] All definition-of-done items in `MODULAR_CAPABILITY_ARCHITECTURE.md` are satisfied.
- [ ] Full targeted invariant suite and release build matrix pass.
- [ ] Three fresh parallel audits find no actionable correctness or ownership gap.
- [ ] ROZT and `rust_refactor` worktrees are clean and checkpointed.
