# ROZT modular refactor tracker

This ledger tracks the implementation of `docs/design/MODULAR_CAPABILITY_ARCHITECTURE.md`. A phase is complete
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
- [x] Focused crash/race/authority tests pass.
- [x] Actionable lint, formatting, diff, and module-size checks pass.

## Phase B — mechanical ownership modules

- [x] Record baseline crate/module LOC, coupling, visibility, and public-surface reports.
- [x] Split `newvolim-io` into metadata, source providers, arrays, transforms, timeline, pyramid.
- [x] Split `newvolim-render` into composition, contracts, packets, annotations, planner.
- [x] Split WGPU implementation into a real library and thin binary.
- [x] Split portable session ownership into source opening, chunks, layers, annotations, cache,
  renderer context.

Structural baseline evidence (2026-11-02): `docs/audits/MODULAR_REFACTOR_METRICS.md` records the characterized
pre-migration owner sizes and repeatable size, semantic-coupling, and visibility commands. The
current snapshot has no production source above 5,000 lines (250 checked); its 255-module semantic
graph establishes the cleanup baseline for compatibility imports, visibility bridges, and cycles.
Final visibility/public-surface results remain a Phase F gate rather than being mistaken for a
mechanical-move result.

WGPU/portable evidence (2026-11-02): the WGPU executable is a three-line launcher over the
reusable library implementation; encoding and inline tests are separate modules. `move-module-file`
could not perform the initial root-to-library move because a Cargo binary root has no standard
external-module declaration, so that one ownership move used an audited `apply_patch` move; all
subsequent module extractions used release-verifying `rust-refactor` transactions. Portable
`LocalSession` now has separate source-open, layers/timeline, annotations, layer-plan, page-cache,
chunk-IO, ray-context, and annotation-IO implementation modules. The outer session separately owns
renderer context, decoded-chunk cache, packed-page cache, and source opening; its 2,244-line inline
test module was extracted as well. Stable facade paths remain re-exported from the existing library
and session modules. Tool-generated `use super::*` compatibility imports remain in the private
page-cache, chunk-IO, and source-open owner modules; minimizing one of them currently incurs a full
crate release verification, so the renderer context was minimized now and the others remain an
explicit later mechanical cleanup rather than expanding this batch.

Release verification compiled both complete test suites after the moves. Focused portable tests
covering annotation persistence, compressed chunk decoding, and cross-dataset rigid placement pass
3/3; the full portable run passes 70 tests, ignores 31 adapter/measurement tests, and has 37
pre-existing fixture/global-state failures (principally the intentionally untracked `test-data`
stores, plus shared-cache count assertions when the suite is parallel). The WGPU suite passes both
host-only packet tests, ignores six adapter tests, and its sole remaining host test requires the
same absent `test-data` store. All extracted files are below 2,500 lines (largest: portable tests
2,236; WGPU implementation 2,043), `git diff --check` is clean, and no refactor journal remains.

IO/render evidence (2026-11-01): `rust-refactor extract-inline-module` moved the IO metadata,
array, affine-transform, transform-graph, timeline, pyramid, and error ownership into direct
modules, with local/HTTPS/S3 providers nested below `source`; render now has composition,
contracts, packets, annotations, and planner modules. Every write transaction passed release
`cargo check`. `cargo test --release -p newvolim-render` passes 31/31; the IO suite compiles and
passes 26/29, with its remaining three tests failing only because their committed fixture paths
are absent (`NotFound`). The tool supported all module moves; only the initial temporary
release-wrapper became unnecessary once the release-only verifier landed and was removed.
- [x] Split server job repository/coordinator/publication/cleanup and per-definition modules.
- [x] Reorganize UI into core/view/services/features without semantic changes.
- [x] Remove empty/remnant directories and collapse genuinely trivial forwarding directories.
- [x] Every production Rust file remains below 5,000 lines; aim below 2,500 for active modules.

Gate:

- [x] Every move was performed transactionally by `rust_refactor` or documented as unsupported.
- [x] Directly affected crates pass release checks after each batch.
- [x] Native and WASM phase-gate builds pass.

UI ownership batch evidence (2026-11-02): the UI composition root was physically grouped into
`core`, `services`, `view`, and feature-family directories while explicit `#[path]` facade
declarations preserve the existing logical module paths and cache/runtime ownership. `Session`,
`App`, and the workspace components were extracted with `rust_refactor`; `app.rs` fell from 4,394
to 2,254 lines and every production file in this UI batch is below 2,500 lines. The baseline WASM
coupling report found the expected compatibility SCC (50 modules and 7,146 internal references),
which is deliberately left for the later semantic-decoupling phase rather than changing behavior
inside a mechanical move. `move-module-file` could not both create the physical hierarchy and
retain the old direct-child logical paths, so the physical file moves used the documented manual
fallback and explicit facades. The already-applied `Session` extraction also required manual
journal finalization after its verifier was interrupted and rustfmt changed the recorded hash.
Native and WASM release checks pass, and `cargo test --release -p newvolim-ui --lib` passes 54/54,
including updated structural ownership checks against the new service paths.

UI transport follow-up evidence (2026-11-02): the typed tracking endpoint builders now live in
`api/tracking.rs` behind the existing internal API facade. `api.rs` is 2,369 lines, the child has
explicit imports, and a focused parity test proves typed targets and URL helpers share the exact
route contract. Focused tests pass 3/3 and minimal/default WASM release checks pass.

UI logical-boundary follow-up (2026-11-02): the physical groups are now real nested Rust modules;
`app.rs` no longer declares dozens of `#[path]` siblings. Effective historical app visibility is
spelled `pub(in crate::app)` rather than changing accidentally with nesting. Workspace pages and
ribbon bodies use typed mount-adapter tables, and extracted `Session`, application, and workspace
views use explicit imports rather than `use super::*`. The root compatibility glob bridges and
feature path aliases are now removed; shell mutations cross a typed `SessionUiCommand`, while
scientific state remains owned by the existing headless domain stores. Native release tests pass and both default and minimal
WASM release checks pass. The refactor tool's import minimizer attempted a forbidden debug verifier
and missed a sibling re-export, rolled back cleanly, and was replaced by audited patches; its debug
artifacts were removed.

Server ownership evidence (2026-11-02): `rust_refactor` transactionally extracted the
`JobStore` persistence repository, cleanup coordinator, publication coordinator, execution owner,
and crash-recovery owner from `job_store/store.rs`; the remaining facade/coordinator is 1,075
lines. It also extracted the definition registry, dataset-lease manager, conversion progress,
job monitor, artifact ownership, inline tests, and the inspect, OME-Zarr conversion, and label
measurement definition families from `job_store.rs`. A second transactional batch extracted the
collection/movie/pyramid, bead/registration, SAM/training, and Cellpose/StarDist helpers into four
cohesive definition-family owners. `rust_refactor` deliberately refused the feature-gated trait
implementations as cfg-dependent syntax; those complete impl blocks were therefore moved unchanged
with the documented `apply_patch` fallback, retaining every `#[cfg]` guard. Temporary parent
re-exports were removed and all seven definition owners now use explicit imports instead of
`use super::*`. `job_store.rs` is 1,375 lines, `job_store/store.rs` is 1,087 lines, and the four new
family owners are 253--345 lines. Every successful tool transaction passed its release verifier;
the final server release check and focused job-store tests pass after the full family move. The
publication-gating fixture now creates the complete upload-session manifest required by deferred
admission, and `separate_output_cannot_succeed_until_publication_is_acknowledged` passes without
weakening the live-upload lease invariant.

## Phase C — canonical static capability registries

- [x] UI workspace/ribbon/pane/tool/job-form registry is the sole composition authority.
- [x] Job plugin registry is the sole definition/dispatch authority.
- [x] Compute backend registry is the sole backend factory authority.
- [x] Dataset source registry is the sole source-provider authority.
- [x] Renderer registry is the sole selection/execution authority.
- [x] Overlay registry is the sole overlay discovery/loading/composition authority.
- [x] Registry ID/version uniqueness and advertised/dispatch parity tests pass.

Portable renderer authority evidence (2026-11-02): renderer-core owns stable backend order and
execution identities; the portable crate attaches those identities to one parity-checked table of
typed direct/scene function pointers. Demand, Palace, and WGPU have separate executor functions,
with no backend-selection match in either execution path and no executor-driven fallback. The
adapter/descriptor parity test and renderer exact-receipt/backend-substitution tests pass in
release. Mechanical extraction also reduced portable `routes.rs` from 4,348 to 2,157 lines through
three release-verifying `rust_refactor` transactions, with explicit imports replacing generated
parent globs.

## Phase D — GUI-independent services and shared resources

- [x] Dataset domain models and operations compile without Leptos.
- [x] Plane loading/cache/retry state machine is a headless service.
- [x] Scene mutation/render request state machine is a headless service.
- [x] Annotation/label/measurement/tracking operations are headless services.
- [x] Job/catalogue/publication/cleanup operations expose narrow application services.
- [x] Leptos components only project snapshots and emit typed commands.
- [x] Resource pools are keyed by complete authority and shared safely across panes/tabs.
- [x] Closing/replacing one pane cannot cancel another pane's leased resource.

## Phase E — feature gates and unavailable capabilities

- [x] Features select UI capabilities and feature-owned heavy dependencies.
- [x] Features select job plugins and compute backends.
- [x] Features select source providers, renderers, and overlays.
- [x] Persisted missing plugins project as inspectable `UnavailableCapability` values.
- [x] Minimal local, default, all-feature, and selected single-capability release builds pass.
- [x] Browser-compatible minimal/default/all-feature WASM builds pass.

Dataset-source registry evidence (2026-11-02): `newvolim-io` now exposes the stable/versioned
`DatasetSourcePlugin` catalogue and the bounded, provider-neutral `DatasetReadSource`
`stat`/`read_range`/`list` contract. Local, HTTPS, and S3 advertise exact capabilities and missing
providers or unsupported operations fail explicitly without transport fallback. NGFF root and
array interpretation has one shared byte-to-domain path; the legacy `DatasetSource` and store
methods delegate to it. Mutation is a separate `DatasetMutationSource` trait, so a read capability
cannot satisfy a publication boundary. Byte-fixture parity tests exercise the same metadata and
array documents through all three stable plugin identities. Focused release suites pass with no
default features (5 tests), defaults (6), and all features (6), including feature-off discovery,
duplicate rejection, exact unavailability, and advertised/dispatch parity.
The follow-up cleanup moved the pyramid tool and WGPU frame implementation to concrete plugins
behind `DatasetReadSource`; only the explicitly documented compatibility facade and its regression
tests retain `DatasetSource`/`SourceRegistry`. HTTPS now uses bounded native HEAD and Range
requests, while S3 uses OpenDAL stat, ranged read, and bounded recursive list operations.
`reqwest`, `opendal`, and `pollster` are optional and disabled-feature stubs keep stable public
types while returning exact unavailable errors. Release checks pass with no source feature, each
single source feature, defaults, and all features; the focused minimal/default/all source suites
pass 5/6/6 tests and the WGPU consumer passes its release check.

UI Phase E evidence (2026-11-02): `newvolim-ui` now has default-on feature families for pages,
ribbons, panes, tools, job forms, and annotation/label/measurement/tracking/movie overlays. The
canonical registry always compiles stable IDs and versions; its `compiled` projection gates tabs,
ribbon entries/tools, sidebar overlay mounts, and job forms. Job forms additionally intersect with
the server-advertised definition catalogue. Persisted capabilities which are unknown, version
incompatible, omitted from the build, or lack an installed server definition remain inspectable
`UnavailableCapabilityCard` data, and direct URLs/forms render unavailable cards rather than
falling back. Registry uniqueness, ordering, typed parity, compiled-subset, server-intersection,
and unavailable-projection tests pass in the 73-test native release suite with default and minimal
features. Minimal, default, `ui-all-browser`, and a selected mixed capability set pass release WASM
checks; `scripts/check-ui-capabilities.sh` records the reproducible matrix. The Leptos/browser
runtime and shared rendering services intentionally remain one coherent platform unit rather than
feature-owned dependencies. The feature-owned label-edit engine is optional. Page/ribbon/pane
presentation and vessel tracing implementations are compile-time elided at their ownership seams.
SAM prompt/correction reducers, tracking policy/lineage reducers, pane/gate policy, and job
projection compile natively without Leptos; browser modules adapt them to reactive transport.

UI round-one remediation (2026-11-02): `WorkspaceView` now stores its pane as the protocol-owned
`PersistedUiCapability { id, version, settings }` envelope. Unknown settings round-trip unchanged;
the old closed pane strings are accepted only by the migration decoder. Restore projects through
the canonical registry, and unknown, version-mismatched, or feature-off panes mount a single
unavailable placeholder without invoking their implementation. Page, ribbon, and pane mount
adapters are compile-time gated at their mount seams; duplicate page/ribbon adapter tables and raw
job-form string dispatch were removed. Catalogue request epochs are held by a private authority
type rather than a view-writable `StoredValue`. The complete-file architecture guard now catches
parent glob imports and re-exports at any location and visibility spelling. Feature presentation is
elided without feature-off domain stubs. Always-on job transport is explicitly an application
service because pyramid/movie submission and retained running-job projection outlive the Jobs page;
tracking transport is shared by measurement overlays while its policy/state is native-owned.

UI Phase-F follow-up boundary: pane/layout types now live in the inward, Leptos-free
`workspace_presentation` module and key render/view consumers import them directly. A declining
budget guard was replaced by a zero-tolerance architecture guard after all view/feature modules
stopped importing the broad `crate::app::{...}` facade. Shared layer discovery now belongs to the
always-on layer-loader service; SAM preview/work-area and tracking controller browser adapters are
compiled only with their capabilities, with explicit unavailable seams at the composition edge.
Live UI endpoint markers now use their canonical contract names; true persisted
compatibility remains limited to policies with a named owner and removal condition, such as the
SAM decoder-training job alias retained until stored manifests migrate.

## Phase F — remove compatibility scaffolding

- [x] Old hardcoded match/dispatch paths are removed.
- [x] Temporary re-exports and broadened visibility are removed or explicitly justified.
- [x] Duplicate state authorities and legacy fallbacks are removed.
- [x] Minimal visibility and coupling reports pass the final policy.
- [x] Documentation describes capability ownership and extension workflow.

Server authority cleanup evidence (2026-11-02): persisted compute IDs now cross one
`ComputeBackendRegistry::resolve_execution` boundary and become a typed embedded-or-batch adapter.
Execution, local admission, running projection, recovery, pause, and cleanup no longer compare raw
backend strings; backend-specific behavior belongs to `BatchBackend`. Mismatched embedded versions
remain explicitly unavailable. The server-only `render_planner` re-export facade was deleted and
callers now use the canonical `newvolim_render::planner` contract directly. The overlay registry
owns requested-capability discovery, typed heterogeneous loader adapters, and composition-entry
construction, removing the planner's second hand-written semantic list. Server release checks,
focused compute/overlay registry tests, and diff checks pass.

Import/visibility closure (2026-11-02): production parent-glob imports are zero and the 2,500-line
architecture gate is part of local verification. Stable IO/render facade exports remain public
crate contracts. Three server types retain crate visibility only where typed callback or
request-lifetime ownership crosses sibling modules; `docs/audits/PHASE_F_REMEDIATION.md` records their owners
and precise narrowing conditions.

## Final verification

Server round-one audit remediation (2026-11-02): publication now persists a `Prepared` intent
before installing a separate output and advances it to `Installed` before catalogue notification;
startup idempotently completes either phase for ordinary and reviewed jobs. Persisted jobs whose
compute backend is absent remain in their durable lifecycle with an explicit unavailable
projection instead of becoming `Lost`. Batch cancellation is a coordinator-owned, child-
checkpointed durable transaction resumed at startup, and the store's single-job cancellation
transition is no longer route-visible. Catalogue scans retain partial-source errors; managed-root
generation markers use retained descriptor-relative atomic writes; catalogue/job route adapters
now pass typed command inputs/results rather than reconstructing Axum extractors inside services.
Source-architecture guards follow the extracted bootstrap/recovery owners. Focused release
verification is recorded with the final audit batch.

- [x] All definition-of-done items in `docs/design/MODULAR_CAPABILITY_ARCHITECTURE.md` are satisfied.
- [x] Full targeted invariant suite and release build matrix pass.
- [x] Three fresh parallel audits find no actionable correctness or ownership gap.
- [x] ROZT and `rust_refactor` worktrees are clean and checkpointed.

Final closure evidence (2026-11-02): independent render, server, and UI audits were repeated after
integration. Their findings were fixed and re-audited: hard cache admission reports the actual
resident outcome; array-reader retention is bounded; native rendering is completely feature
gated; publication recovery quarantines corrupt jobs without poisoning healthy siblings; SLURM
distinguishes active, terminal, and unknown states; catalogue services are transport-free; live
endpoint markers are canonical and compatibility routes name an owner and removal condition;
optional SAM/tracking implementations are compiled out; and view/feature code has zero imports
through the parent composition facade. Architecture/actionable-lint checks and server/UI
minimal/default/all/selected release matrices pass. Focused cache, residency, protocol (63), API
contract (7), renderer (36), UI (94), publication/SLURM, native headless-state, and desktop release
suites pass. The broad portable fixture suite is not a closure gate because its gitignored
`test-data` tree is absent; fixture-independent renderer invariants and all changed-path tests pass.
`rust_refactor` passes its complete release suite and has no uncommitted changes.
