# Phase F remediation ledger

This ledger turns the 2026-11-02 post-extraction inventory into bounded completion work for
`docs/design/MODULAR_CAPABILITY_ARCHITECTURE.md`. An item is closed only when its canonical owner, focused
invariant, and release verification are recorded here or in `docs/plans/MODULAR_REFACTOR_TRACKER.md`.

## Canonical execution authorities

- [x] Renderer registry entries own typed executor adapters; direct and scene execution contain no
  backend-selection match outside the registry.
- [x] Dataset source registry entries own typed open/read adapters; internal consumers no longer use
  the legacy `DatasetSource`/`SourceRegistry` compatibility facade.
- [x] Overlay registry owns discovery/loading/composition adapters, not only descriptors.
- [x] UI page, ribbon, pane, tool, and job-form entries own typed mount/project adapters; mounting
  does not repeat capability selection in components.
- [x] Compute backend execution/recovery/cleanup use `ComputeBackendIdentity`; raw backend strings
  are confined to serde/CLI boundaries.

Feature/overlay evidence (2026-11-02): every overlay descriptor now owns a typed
`OverlayLoaderAdapter`. `OverlayRegistry::load_requested` performs exact installed-capability
selection and invokes a generic `OverlayLoadContext`, allowing server-specific heterogeneous
payload enums without `Any` or a string service locator. The feature store uses that path for
marker points, track segments, and mask volumes; catalogue overlay-dataset traversal remains a
separate catalogue concern. Registry dispatch and the server marker bridge have focused release
tests.

Portable renderer evidence (2026-11-02): renderer-core's ordered descriptors now resolve through a
single portable adapter table whose entries bind the stable `RendererExecution` identity to exact
direct and scene function pointers. Demand, Palace, and WGPU execution are separate typed
functions; neither direct nor scene execution switches on a backend/route enum, and an adapter
cannot advance to a different renderer. A parity test proves every installed portable descriptor
has exactly one adapter and every adapter maps back to the descriptor's exact backend. The existing
receipt test continues to reject backend substitution.

## Headless state and real module boundaries

- [x] `Session` writable Leptos signals are private; components consume immutable projections and
  dispatch typed commands for authoritative state.
- [x] Remaining annotation, SAM, measurement, presentation, and catalogue transitions move into
  Leptos-free owners or explicitly documented presentation-only adapters.
- [x] `app/core`, `app/services`, `app/view`, and `app/features` are real nested Rust modules; the
  flat `#[path]` compatibility namespace and forwarding-only `mod.rs` files are removed.
- [x] Production `use super::*` imports reach zero; test-only glob imports are permitted.

UI boundary evidence (2026-11-02): `app.rs` now declares only the four ownership roots and contains
no path-based child declarations. Their `mod.rs` files own the real modules. The former flat
`pub(super)` boundary is represented explicitly as `pub(in crate::app)`, preserving behavior while
making cross-owner coupling visible to semantic visibility analysis. Workspace pages and ribbon
tabs mount through typed, parity-sized adapter tables instead of nested page conditionals and a
ribbon match. The mechanically extracted child and root glob imports were replaced with explicit
interfaces. Feature families now own real nested modules instead of compatibility aliases. Shell
state changes cross `SessionUiCommand`; annotation, SAM, measurement, presentation, and catalogue
state continue through their headless store commands. A structural UI test rejects parent glob
imports, path aliases, and direct component writes to authoritative Session shell state.

`rust_refactor minimize-parent-imports` was not used after it attempted a debug-profile verifier
despite the release-only policy and missed a sibling re-export. It rolled back; `target/debug` was
removed immediately and no transaction journal remains. The audited fallback used `apply_patch`,
`cargo fmt`, native release tests (73/73), and default/minimal WASM release checks.

## Compatibility and visibility

- [x] Remove source-provider aliases and `SourceRegistry::providers()` compatibility projection.
- [x] Remove the server `render_planner` re-export facade after callers use `newvolim_render`.
- [x] Remove UI compatibility aliases/re-exports that are not stable crate contracts.
- [x] Run semantic visibility reduction after module nesting; document every remaining public bridge
  as a real contract or with an owner and removal condition.
- [x] Remove the empty non-package `crates/newvolim-label-edit/src` directory.

## Remaining ownership splits

The 5,000-line ceiling already passes. These active owners remain above the 2,500-line design
target and require cohesive splits rather than arbitrary line slicing:

- [x] portable `routes.rs`: payload, slices, demand, and execution owners;
- [x] server `main.rs`: bootstrap/router versus frame/render worker;
- [x] feature store: labels, objects, gates/review, and tracking owners;
- [x] `job_runner.rs`: collection, registration, measurement, SAM inference, and training adapters;
- [x] protocol and API contracts: contract/endpoint families;
- [x] server job routes and dataset API: thin route families over application services;
- [x] UI API: transport families without domain decisions.

UI transport evidence (2026-11-02): a release-verifying `rust_refactor` transaction moved the 16
tracking URL/typed-target builders into `api/tracking.rs`. The parent API facade is 2,369 lines and
the tracking transport owner is 366 lines with explicit dependencies and no parent glob. A parity
test proves the typed tracking targets and retained URL helpers render the same route contracts.
The focused tracking suite passes 3/3, and both default and no-default-feature WASM release checks
pass.

Protocol ownership evidence (2026-11-02): three release-verifying `rust_refactor` transactions
extracted the durable job/runtime envelope (880 lines), authentication/policy contracts (107
lines), and model/annotation-snapshot/SAM-mask contracts (545 lines) from
`newvolim-protocol/src/lib.rs`; the root is now 2,474 lines. The API-contract endpoint catalogue
is a real 2,311-line `endpoint::endpoints` child beneath a 496-line route-contract core. Extracted
protocol owners and the endpoint catalogue use explicit imports rather than production parent
globs. Stable root re-exports remain intentional public wire paths. The complete protocol release
suite passes 62/62 and the API-contract release suite passes 5/5.

Portable ownership evidence (2026-11-02): transactional `rust_refactor` moves extracted 751 lines
of direct packet/Palace work, 822 lines of orthogonal slicing/crops/profiles, and 621 lines of
demand planning/chunk access into `routes/{direct,slices,demand_plan}.rs`. `routes.rs` is 2,157
lines after formatting. The generated parent globs were immediately replaced with explicit
imports. The portable release check, adapter parity test, and all 35 renderer release tests pass.

Feature-store ownership evidence (2026-11-02): transactional member moves extracted label
rendering/inspection (790 lines) and tracking/query operations (880 lines); a transactional item
move extracted native/CSV/Parquet object-table IO (802 lines). `feature_store.rs` is 2,254 lines and
`feature_store/store.rs` is 2,366 lines. The cfg-gated test-only CSV wrapper was deliberately left
with its parent after the tool rejected cfg-dependent syntax. Generated production glob imports
were minimized; the object-IO minimizer missed `std::fs`, rolled back, and the audited explicit
imports pass the server release check. Focused registry/server loader release tests pass. The broad
feature-store test filter still has its known fixture/global-state parallel failures, while 21 tests
pass; no ownership-move compile or focused invariant failure remains.

Server workflow ownership evidence (2026-11-02): release-verifying transactional moves extracted
SAM training (1,127 lines) and collection analysis (724 lines) from `job_runner.rs`, whose remaining
1,695-line facade owns the smaller registration, measurement, inference, and validation adapters.
Job batch admission/co-ordination moved to a 522-line owner, leaving `job_routes.rs` at 2,133 lines;
metadata value conversion moved out of `dataset_api.rs`, leaving it at 2,455 lines. The server root
now delegates startup/router construction to `bootstrap.rs`, frame transport encoding to
`frame_encoding.rs`, state ownership to `app_state.rs`, and shared application boundaries to
`server_services.rs`; `main.rs` is 2,488 lines. `rust_refactor` rejected the cfg-dependent frame
executor move, so the scientific render executor remains cohesive in the root rather than being
partially moved or having its cfg semantics weakened. The server release check, formatting, diff,
and 2,500-line design policy pass. Generated parent-glob imports were replaced by explicit
dependencies across server bootstrap/services, job runners, job routes, and the job store.

Import/visibility closure evidence (2026-11-02): production Rust sources contain no
`use super::*`; dedicated test modules retain that conventional test-only import. IO, render,
portable-session, and server extraction owners now name their dependencies, and release checks
pass for IO, portable, and server plus 36/36 render tests. `check_architecture_boundaries.sh`
fails on a production parent glob or any unexplained Rust source above 2,500 lines and runs from
the local verification entry point.

The remaining visibility bridges are intentional and have explicit removal conditions:

- `newvolim-io` and `newvolim-render` facade re-exports are stable downstream crate API paths,
  owned by those crates; remove them only through a versioned API migration with callers moved.
- `ResolvedJobInput` and `OwnedArtifactInventory` remain `pub(crate)` because the crate-level typed
  job-definition catalogue and runner exchange those callback types across sibling modules; the
  job-store owner may narrow them when that callback contract becomes opaque or moves under one
  module owner.
- `DatasetLeaseGuard` remains `pub(crate)` because the server render request owns its read leases
  for the full request lifetime; it can narrow only when that request owner moves behind the job
  store's lease API.

## Render/data-path round-one remediation

- WGPU frame dependencies no longer activate IO/render defaults. Source features are explicit and
  forwarded through portable/server manifests, so minimal builds cannot advertise hidden transports.
- Source descriptors own a typed authorized-open adapter and reject kind/adapter disagreement.
  The WGPU executable now opens local, HTTPS, and S3 inputs only through `SourceRegistry`.
- Provider-neutral reads expose canonical authority and per-asset revision (local mtime+length,
  HTTP ETag/Last-Modified, S3 ETag). Packed pages require immutable dataset/publication/source
  identity and additionally key instance, array path, dtype, level, time, and channel. Identity
  rebinding invalidates the layer, and scalar-range entries are co-evicted with their page keys.
- Renderer registries reject execution/backend mismatch; overlay registries reject loader/semantic
  mismatch. The feature-store loader uses a registry narrowed to marker/mask semantics rather than
  advertising session-owned projected/world annotation loading.
- Direct rendering consumes the renderer-core admission order and creates an exact successful
  execution receipt. A failed executor may only advance to the next admitted descriptor.
- Render HTTP/WebSocket boundaries return machine-readable `unavailableCapability` when no renderer
  is compiled, instead of entering the route and surfacing an internal error.

Focused release evidence is recorded after the minimal/default/selected matrix below completes.

## Completion verification

- [x] Minimal/default/all/selected release feature matrices pass for server, IO/render, and UI WASM.
- [x] Native UI/server release checks and focused invariant suites pass.
- [x] Module size, semantic coupling, semantic visibility, formatting, diff, and actionable lint gates
  pass with no unowned exception.
- [x] Three fresh parallel audits find no actionable correctness or ownership issue.
- [x] ROZT and `rust_refactor` are checkpointed with clean worktrees.
