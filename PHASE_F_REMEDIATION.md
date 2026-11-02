# Phase F remediation ledger

This ledger turns the 2026-11-02 post-extraction inventory into bounded completion work for
`MODULAR_CAPABILITY_ARCHITECTURE.md`. An item is closed only when its canonical owner, focused
invariant, and release verification are recorded here or in `MODULAR_REFACTOR_TRACKER.md`.

## Canonical execution authorities

- [ ] Renderer registry entries own typed executor adapters; direct and scene execution contain no
  backend-selection match outside the registry.
- [ ] Dataset source registry entries own typed open/read adapters; internal consumers no longer use
  the legacy `DatasetSource`/`SourceRegistry` compatibility facade.
- [ ] Overlay registry owns discovery/loading/composition adapters, not only descriptors.
- [ ] UI page, ribbon, pane, tool, and job-form entries own typed mount/project adapters; mounting
  does not repeat capability selection in components.
- [x] Compute backend execution/recovery/cleanup use `ComputeBackendIdentity`; raw backend strings
  are confined to serde/CLI boundaries.

## Headless state and real module boundaries

- [ ] `Session` writable Leptos signals are private; components consume immutable projections and
  dispatch typed commands for authoritative state.
- [ ] Remaining annotation, SAM, measurement, presentation, and catalogue transitions move into
  Leptos-free owners or explicitly documented presentation-only adapters.
- [x] `app/core`, `app/services`, `app/view`, and `app/features` are real nested Rust modules; the
  flat `#[path]` compatibility namespace and forwarding-only `mod.rs` files are removed.
- [ ] Production `use super::*` imports reach zero; test-only glob imports are permitted.

UI boundary evidence (2026-11-02): `app.rs` now declares only the four ownership roots and contains
no path-based child declarations. Their `mod.rs` files own the real modules. The former flat
`pub(super)` boundary is represented explicitly as `pub(in crate::app)`, preserving behavior while
making cross-owner coupling visible to semantic visibility analysis. Workspace pages and ribbon
tabs mount through typed, parity-sized adapter tables instead of nested page conditionals and a
ribbon match. The three mechanically extracted child glob imports were replaced with explicit
imports. Three root compatibility glob bridges remain (`services`, `view`, `features`) and keep
this checklist item open until their explicit public-in-app surfaces are generated and reduced.

`rust_refactor minimize-parent-imports` was not used after it attempted a debug-profile verifier
despite the release-only policy and missed a sibling re-export. It rolled back; `target/debug` was
removed immediately and no transaction journal remains. The audited fallback used `apply_patch`,
`cargo fmt`, native release tests (73/73), and default/minimal WASM release checks.

## Compatibility and visibility

- [ ] Remove source-provider aliases and `SourceRegistry::providers()` compatibility projection.
- [x] Remove the server `render_planner` re-export facade after callers use `newvolim_render`.
- [ ] Remove UI compatibility aliases/re-exports that are not stable crate contracts.
- [ ] Run semantic visibility reduction after module nesting; document every remaining public bridge
  as a real contract or with an owner and removal condition.
- [ ] Remove the empty non-package `crates/newvolim-label-edit/src` directory.

## Remaining ownership splits

The 5,000-line ceiling already passes. These active owners remain above the 2,500-line design
target and require cohesive splits rather than arbitrary line slicing:

- [ ] portable `routes.rs`: payload, slices, demand, and execution owners;
- [ ] server `main.rs`: bootstrap/router versus frame/render worker;
- [ ] feature store: labels, objects, gates/review, and tracking owners;
- [ ] `job_runner.rs`: collection, registration, measurement, SAM inference, and training adapters;
- [ ] protocol and API contracts: contract/endpoint families;
- [ ] server job routes and dataset API: thin route families over application services;
- [ ] UI API: transport families without domain decisions.

## Completion verification

- [ ] Minimal/default/all/selected release feature matrices pass for server, IO/render, and UI WASM.
- [ ] Native UI/server release checks and focused invariant suites pass.
- [ ] Module size, semantic coupling, semantic visibility, formatting, diff, and actionable lint gates
  pass with no unowned exception.
- [ ] Three fresh parallel audits find no actionable correctness or ownership issue.
- [ ] ROZT and `rust_refactor` are checkpointed with clean worktrees.
