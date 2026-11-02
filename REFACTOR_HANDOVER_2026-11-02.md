# ROZT physical-module refactor handover — 2026-11-02

## Why this handover exists

The active goal is to finish `PHYSICAL_MODULE_REORGANIZATION_PLAN.md` and every tracked finding in
`PHYSICAL_MODULE_AUDIT_ROUND1.md`. The owner asked for a modular/plugin-like codebase that is
correct by design, keeps data/operations separate from GUI plumbing, avoids forwarding facades and
broad service locators, and uses one clear physical owner per type. Files must remain below 5,000
lines; one struct per file is preferred when the struct is substantial.

The latest explicit rendering requirement is important: conversion of sparse annotations into
render primitives is acceptable only when the API supports a performant renderer. Dense labels,
masks, scalar fields, and volumes must stay on chunk/texture/volume paths rather than expanding to
one primitive per voxel.

The goal is paused at the owner's request after this handover. Do not infer that the refactor is
complete.

## Repository and execution constraints

- Checkout: `/data/henriksson/github/claude/newvolim`
- Use `apply_patch` for semantic edits. Mechanical file moves may use the refactor tooling or a
  carefully reviewed mechanical move.
- Release builds only. Do not create or use debug builds.
- Batch edits and avoid recompiling after every small change.
- Use parallel workers when tasks are disjoint.
- Preserve unrelated/user work; do not reset or discard the dirty tree.
- Do not restart the ROZT server merely for this refactor. If explicitly requested later, follow
  `AGENTS.md` and use `scripts/serve-teresa.sh`.

## Architectural work already landed

The following is complete and committed:

- Scene/annotation domain was made format-neutral. QuPath is an interchange adapter, graph
  annotations are generic topology, and vessel code is only a producer/consumer.
- Annotation rendering uses immutable, revision-bound flat primitive batches with opaque validated
  source spans. Projection appends transactionally into renderer-owned reusable buffers.
- The real Palace/native frame hot path now reuses both projection scratch and final annotation
  packet vectors; the per-frame opacity map and intermediate full-frame vector are gone.
- CPU picking walks the same immutable batch without reconstructing annotation overlays.
- Annotation opacity/geometry and shared annotation lanes are validated by construction and on
  deserialization. Allocation-heavy compatibility projection APIs are test-only.
- Dense labels/masks remain volume/texture resources. See `docs/annotation-rendering.md`.
- `JobStore`, `FeatureStore`, server dataset routes, UI render execution, and UI feature request
  lifecycles have explicit owners and narrow dependencies.
- No server route handler receives `State<AppState>`; typed Axum substates are used instead.
- Server namespaces were consolidated (`collections`, `views`, dataset image groups, feature
  tracking). The views grab-bag was split and collection crop computation moved out of transport.
- Annotation storage was split into layer, binding cache, owner, persistence, ROI, and model/state
  owners, and its SCC was removed.
- UI `Session` no longer has a `Deref` proxy or public writable `RwSignal` fields. Identity, shell,
  analysis, plate, movie, tracking, proofreading, vessel, and rendering requests use typed owners
  and admitted/latest request lanes.
- Native UI, default WASM UI, and no-default WASM UI passed after commit `41dec80`.
- Scientific protocol DTOs were split by domain in `561846c` (66 release tests pass).
- Scattered annotation/session-state impls were consolidated and the UI whole-crate label-map
  alias removed in `d67ea64`.
- WGPU physical extraction landed in `ae9bf53`; desktop command extraction landed in `504aebb`.

Important recent commits, newest first before the current dirty work:

```text
d67ea64 Consolidate protocol type ownership
504aebb split desktop commands by concern
ae9bf53 refactor wgpu frame implementation owners
561846c Split scientific protocol by domain
aeba4e1 Narrow job route authority
e643fbd Finish transport-neutral catalog access
41dec80 Fix browser UI authority boundaries
e76bba7 Separate job application authority from transport
6ec74ff Eliminate broad state from server routes
731f4cb Close final UI request authority gaps
4e4cb07 Narrow dataset route authority
1fca318 Narrow catalog route authority
7bbeb2d Narrow saved-view route authority
7b5aa28 Guard migrated server route substates
eddef43 Narrow collection and snapshot route authority
f1cc5a2 Make annotation store dependency direction acyclic
3288749 Make annotation projection valid and allocation-stable
653e77b Consolidate server domain namespaces
fd4092e Split annotation store into explicit owners
c242f15 Own session identity transitions explicitly
```

Use `git log --oneline` for the full sequence; many earlier checkpoints are intentionally small.

## Last verified audit state

- UI post-fix audit was clean: native, default WASM, and no-default WASM release checks passed; no
  presentation-owned request authority, no controller retaining/capturing `Session`, no writable
  projections, no UI facade, and zero UI SCCs.
- Server/render audit findings were fixed, including table-content revisions with a bounded cache,
  transport-neutral metadata/SAM/catalog application layers, exact tracking IDs, grouped
  `JobStoreConfig`, Palace packet pooling, explicit render exports, and zero broad route state.
- Route-local `JobStoreRouteState`/`UploadRouteState` wrappers landed in `10fd26b`; no external
  `FromRef<AppState>` impl remains on the stores.
- The WGPU SCC removal landed in `cc91d54`; CLI/source plumbing is outside the implementation
  family and shared renderer internals have a lower `implementation/common.rs` owner.
- The complete structural guard suite now passes: 672 modules, 1,681 edges, zero SCCs; ownership,
  architecture, physical-layout, module-size, and diff guards are clean.
- No source file exceeded 5,000 lines.

## Current dirty tree

All code batches are committed. Only the two tracking/handover Markdown files should be dirty:

- `PHYSICAL_MODULE_AUDIT_ROUND1.md`
- `REFACTOR_HANDOVER_2026-11-02.md`

Do not reset them. The audit document records completed rounds and the final workspace findings.
Update its final checkboxes only after the release matrix and final parallel clean audit pass.
`PHYSICAL_MODULE_REORGANIZATION_PLAN.md` still has its three top-level completion boxes unchecked.

At handover time, inspect the exact tree with:

```bash
git status --short
git diff --check
```

Do not assume this document's path list supersedes `git status`.

## Remaining work in order

1. Re-run the structural guards if any code changes:

   ```bash
   bash scripts/check_module_cycles.sh
   bash scripts/check_type_ownership.sh
   bash scripts/check_architecture_boundaries.sh
   bash scripts/check_physical_layout.sh
   bash scripts/check_module_sizes.sh
   git diff --check
   ```

   Current expected outcome is already achieved: zero SCCs and no ownership/architecture findings.

2. Run the final release matrix, avoiding duplicate concurrent Cargo invocations:

   ```bash
   cargo check --release -p newvolim-scene
   cargo check --release -p newvolim-render
   cargo check --release -p newvolim-portable
   cargo check --release -p newvolim-protocol
   cargo check --release -p newvolim-wgpu-frame
   cargo check --release -p newvolim-server
   cargo check --release -p newvolim-server --no-default-features
   cargo test --release -p newvolim-server --lib --no-run
   cargo check --release -p newvolim-ui
   cargo check --release -p newvolim-ui --target wasm32-unknown-unknown
   cargo check --release -p newvolim-ui --target wasm32-unknown-unknown --no-default-features
   cargo check --release -p newvolim-desktop
   ```

   If desktop is blocked by host GUI system libraries, distinguish that external dependency from a
   Rust compile error and still compile its library/dependencies where possible.

3. Perform one final parallel clean audit across:

   - server/render/data authority and performance;
   - UI request/state/feature-boundary correctness;
   - workspace physical layout/plugin boundaries.

   Fix any concrete finding and repeat the affected audit. Earlier audit rounds are documented in
   `PHYSICAL_MODULE_AUDIT_ROUND1.md`; the final result must actually be clean, not merely marked.

4. Mark the remaining tracking checkboxes complete, commit the tracking/handover documents and any formatting
   cleanup, ensure a clean worktree, then mark the active goal complete.

## Performance-sensitive annotation API contract

Preserve these rules during any follow-up cleanup:

- persisted semantic annotations are converted once per revision into an immutable primitive batch;
- one source annotation owns one opaque source/picking span;
- renderers append camera projection into reusable caller-owned storage;
- Palace/native rendering reuses both projection scratch and the final packet vector;
- render backends do not branch on semantic annotation variants;
- CPU picking uses the same immutable batch;
- dense labels and masks remain texture/volume resources;
- a derived mesh may be cached as its own revisioned resource, but never expand a dense volume per
  frame;
- new public convenience APIs must not quietly reintroduce per-frame allocation.

The authoritative design note is `docs/annotation-rendering.md`.

## Known-good safety facts

- Repository server exposure authorization is persistent in `AGENTS.md`; it is unrelated to this
  refactor and the server was not restarted during the final module work.
- No destructive reset/checkout was used.
- No `.rust-refactor-transaction*` artifacts should remain; verify before the final commit.
- The old `config.rs`, `store::store`, broad UI API facade, and root image-group/tracking/view/
  collection namespaces were intentionally removed. Do not restore compatibility facades to make
  imports compile.
- Fix dependency direction at the owner boundary rather than adding SCC/ownership allowlists unless
  an external trait adapter genuinely has no local-wrapper alternative.
