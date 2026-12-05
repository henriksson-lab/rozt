# Post-refactor architecture cleanup plan

Status: active under the goal created 2026-11-02.

This tracker records every actionable finding from the latest independent server, UI, workspace,
property-trait and rendering audits. Detailed property, client transport/cache and Palace work lives
in the linked plans; this file owns sequencing and closure so findings cannot disappear between
batches.

## Governing rules

- Fix authority and data-flow boundaries before moving files for appearance.
- Preserve existing persisted and browser/server wire contracts through explicit adapters and
  fixtures. Remove compatibility only with evidence that no supported consumer remains.
- Use concrete exhaustive DTOs at wire/persistence boundaries and narrow optional traits behind
  them. Avoid universal repositories, service locators and dynamic dispatch in per-row/per-pixel
  hot paths.
- Keep domain scientific state typed. Properties do not replace geometry, topology, division
  outcomes, transforms, render primitives or provenance records.
- Benchmark before and after performance changes. A structurally cleaner path that adds warm-frame
  work is incomplete.
- Release-only builds/tests. Batch edits and run targeted checks before broad matrices.
- After implementation, repeat independent server, UI, workspace, property and performance audits;
  every actionable finding must be fixed or explicitly rejected here with evidence.

## A. Shared properties and querying

Authoritative design: `docs/plans/PROPERTY_SYSTEM_PLAN.md`.

- [x] Add canonical concrete property key/value/schema/provenance/subject/scope/patch/predicate
      contracts with validation and legacy wire fixtures.
- [x] Add narrow schema, subject-resolution, query and mutation ports; domains implement only the
      capabilities they support.
- [x] Adapt tracking/lineage first, including division/link subjects, while retaining dedicated
      daughter-outcome and topology commands.
- [x] Reuse one typed versioned-document/CAS primitive where tracking and metadata genuinely share
      atomic persistence semantics.
- [x] Adapt image metadata and remove duplicated conversions/formatting without initially changing
      its persistence contract.
- [x] Adapt annotation measurements/metadata with QuPath foreign-field round-trip preservation.
- [x] Split trace algorithm/provenance state from editable graph/node/edge properties and retain
      backward readers for string attributes.
- [x] Compile common scalar predicates once against columnar batches; keep polygon/time/track
      expressions domain-specific.
- [x] Add shared headless UI drafts, typed inputs, chips, editor rows and column descriptors; adapt
      track/lineage and metadata first.
- [x] Add delta overlays/compaction only for high-cardinality editable data whose benchmarks require
      it; keep values dataset-local and rendering property-free. Release evidence shows no generic
      delta store is currently warranted; review edits retain their existing sparse overlay.

## B. Client fetch, cache and startup correctness

Authoritative design: `docs/plans/CLIENT_RENDERING_TRANSPORT_AND_CACHE_PLAN.md`.

- [x] Replace status-only retry policy with typed transport/permanent/retryable/cancelled outcomes.
- [x] Make single-flight owners publish typed outcomes and allow exactly one waiter to take over a
      retryable failed fetch.
- [x] Preserve generation/cancellation authority during backoff and guarantee failed claims cannot
      poison cache state or create false hits.
- [x] Preserve the last valid frame and show a temporary retrying state; after exhaustion surface
      the original cause rather than `shared source chunk fetch ended without inserting chunk`.
- [x] Add headless concurrency/state-machine tests and browser regressions across several datasets,
      including `2079_merged_registered`.

## C. 3D rendering performance and API

Authoritative design: `docs/plans/PALACE_RENDERING_OVERHAUL.md`.

- [x] Compare current and pre-refactor release builds with identical datasets, camera traces,
      viewport/configuration and cold/warm state.
- [x] Attribute end-to-end latency and allocations across admission, planning, preparation,
      residency, GPU, overlay, readback, encode, wire, decode and presentation.
      Phase telemetry, the allocation profiler, and revision-keyed transfer counters now cover the
      warm path; the release gate proves zero camera-invariant preparation or upload work.
- [x] Remove all camera-invariant planning, hashing, metadata work, geometry expansion, allocation
      and upload from warm frames.
- [x] If evidence requires it, introduce persistent revisioned scene handles, scene deltas,
      camera-only requests and pooled typed binary frame results; do not preserve an internal
      compatibility wrapper on the interactive path.
- [x] Restore known-good warm simple-volume latency and establish scene-class p50/p95 gates while
      retaining byte-identical settled output and depth/picking correctness.
- [x] Verify camera bursts publish useful monotonic frames and one newest full-quality final without
      encoding every intermediate request or starving the latest pose.

## D. Server authority and plugin cleanup

- [x] Make each registered job definition own scientific resolution/admission through a narrow
      `JobResolutionPort` and immutable `ResolvedJobPlan`; keep pinning, leasing, publication and
      persistence generic. Remove central `SubmissionPolicy` branches as definitions migrate.
- [x] Remove the process-global `scientific_session_registry` and fallback `SessionStore`. Inject a
      `DatasetRevisionReader`/`ScientificSessionProvider` into feature manifests and movie jobs.
- [x] Stop exposing raw `JobStore` through route state, control and preview contexts. Add exact
      query, projection, artifact and control services so routes cannot mutate by construction.
      A 2026-11-03 independent audit found remaining read-lease/change-publication leaks in render
      admission, dataset label/scene/gating route state and proofreading application state.
- [x] Split identity persistence, authentication/rate limiting, view-session scope, audit events and
      job-clear tombstones from `AuthStore`; HTTP adapters alone parse/format cookies and headers.
- [x] Separate immutable `CatalogQuery` from `CatalogPublisher`; compose the repeated catalog,
      coordinator, registry and session dependencies once.
- [x] Encode batch admission/compensation as typed persistent states (`Planned`, `Journaled`,
      `Reserved`, `Admitted`, `Committed`) with one recovery path per transition.
- [x] Inject `SourceChunkService` and `BlockingWorkLimiter` as configured process authorities rather
      than hidden `OnceLock` statics.
- [x] After semantic boundaries land, split runner definitions, local/Slurm backends, collection
      discovery/query/decode and server route/runtime concerns into their canonical owners.

## E. UI authority, capability and reuse cleanup

- [x] Replace feature-off `impl Session` no-op stubs with real enabled/unavailable `SamActions`,
      `TrackingActions` and future capability ports.
- [x] Replace controller-held `SessionResources` service locators with immutable authority-bound
      label, annotation, measurement, render and tracking contexts captured per active tab.
- [x] Split the cross-domain `FeatureCommand`/`FeatureEffects` reducer into label, object,
      measurement/gating, tracking, vessel and proofreading owners with typed invalidations.
- [x] Move image-group HTTP/request admission and orchestration out of `core` into a controller;
      keep only the Leptos presentation under the sidebar/view owner.
- [x] Extract a composable base orthogonal/analysis slice pane with shared viewport, gestures, raw
      surface, scale bar and ordered overlay/tool adapters without losing shared caches.
- [x] Make job forms registered adapters owning capability ID, definitions, initialization,
      validation and typed submission instead of branches in one component.
- [x] Further reduce `Session`/lifecycle catch-alls into connection/authentication, activation,
      navigation and feature-effect coordinators while keeping Session as composition root.
- [x] Consolidate latest-request admission primitives where semantics match; keep richer resource
      lifecycle/render state machines separate.
- [x] Replace brittle source-text ownership tests with shared `syn`-based structural guards for
      types, calls, imports, visibility and exact writer receivers while retaining behavioral tests.
- [x] Split large physical files only after their authority boundaries are established; enforce a
      2,000-line UI ceiling and the reviewed physical layout (commits `89fdb6e`, `d784370`).

## F. Workspace contracts, render extensions and ownership

- [x] Make protocol DTO identity feature-independent. Protocol owns one canonical API; optional
      implementation crates use adapters instead of substituting public Rust types by feature.
- [x] Remove serialized `usize/isize`; use validated fixed-width indices/counts and add a guard
      forbidding pointer-width wire fields.
- [x] Replace string-parsed render/admission/storage/progress failures with typed errors and enums;
      stringify only at API/UI boundaries.
      Reopened after the 2026-11-03 audit found proofreading conflict recovery and browser-render
      fallback/capability selection still classifying display strings.
- [x] Turn renderer and overlay registration into static host-composed extension descriptors with
      opaque IDs/capabilities while preserving the exhaustive point/segment/triangle primitive
      boundary.
      Reopened because discovery iterates built-in IDs and production constructs built-ins directly;
      custom opaque IDs are accepted but cannot be discovered through the production host.
- [x] Move overlay models/CPU composition from residency to render; keep Palace packet conversion
      in its adapter and residency focused on request/page/chunk/cache ownership.
- [x] Return typed binary render attachments from portable rendering; desktop/socket adapters own
      Base64/data-URL/IPC encoding and extra copies are removed from interactive paths.
- [x] Split API endpoint contracts by domain and retire unused compatibility tuple/constants only
      after external-consumer evidence.
- [x] Clarify scene versus protocol ownership: scientific scene/domain types should not be owned by
      transport merely because both serialize them.
- [x] Remove the remaining portable route forwarding facade, move WGPU image encoders to the CLI,
      feature-gate unnecessary IO, and physically split `LocalSession` orchestration after semantic
      ownership is settled.
      The production `routes` module is gone; desktop/server import canonical render owners, while
      historical route invariants remain test-only. WGPU Netpbm/PFM and dataset/file IO are owned
      by its opt-in CLI. `LocalSession` state is already split into dataset, layer, chunk and
      annotation owners; its remaining coordinator stays intact pending the active placement edit.

## G. Verification and closure

- [x] Focused legacy serde/persistence fixtures cover every adapted contract.
- [x] Native and WASM minimal/default/selected-feature release matrices pass.
- [x] Server, portable, render, protocol, scene, residency, UI, WGPU and desktop release tests/checks
      pass; optional hardware/toolchain gates report environmental absence distinctly.
- [x] Architecture, type ownership, cycle, physical-layout, module-size and diff guards pass.
- [x] Performance artifacts prove the fetch and 3D regressions fixed end to end, not only in a
      narrow helper benchmark.
- [x] Independent final audits of server, UI, workspace/contracts, shared properties and rendering
      performance report no actionable defect.
- [x] All plan checkboxes are backed by authoritative evidence; ROZT and the dependency changes
      made by this plan are committed. The nested Palace checkout still contains unrelated,
      pre-existing owner work in `Cargo.lock`, `palace-frame/src/lib.rs`, and
      `palace-wgpu/src/lib.rs`; closure deliberately preserves that work instead of claiming or
      committing it. The Palace work owned by this plan is committed as `107e5d1`.

## H. Independent audit round 2026-11-03

- [x] Replace every non-job `JobStore` field with narrow `DatasetReadLeaseService` and
      `DatasetChangePublisher` capabilities; add a semantic guard forbidding the raw store there.
- [x] Preserve typed proofreading failures through the controller, distinguish revision conflicts
      from other HTTP 409 responses, and carry the server's current revision in the problem.
- [x] Replace browser-render string fallback/capability classification with a typed execution
      failure kind; presentation text must not control renderer selection.
- [x] Add one checked durable revision increment primitive and forbid `wrapping_add` for persisted
      CAS/revision fields while retaining documented wrapping for ephemeral UI generations.
- [x] Inject a configured `LoginWorkLimiter` through authentication route state instead of using a
      process-global `OnceLock<Semaphore>`.
- [x] Make overlay discovery semantic/descriptor-driven and inject one host-composed
      `RenderExtensions` authority into server planning, loading and execution; test a custom ID.

## I. Closure audit round 2026-11-03

- [x] Replace renderer/progress display-string control flow with typed internal backend and
      convergence identities; retain strings only at telemetry/wire presentation boundaries.
- [x] Make catalog reconciliation monotonic so an exact active dataset authority cannot be
      downgraded by a later provisional catalog record for the same publication.
- [x] Replace persisted job projection `fetch_add` revisions with checked durable increments and
      propagate or explicitly record typed dataset-change publication failures.
- [x] Reject segment-ID exhaustion instead of letting `saturating_add` reuse `u64::MAX`.
- [x] Either route a real domain query through `PropertyQuerySource` or remove/defer the unused
      speculative query port and DTOs.
- [x] Inject host `RenderExtensions` through portable/desktop direct rendering and picking; keep a
      built-in wrapper only as an explicit compatibility entry point.
- [x] Eliminate all semantic module dependency cycles and the remaining out-of-owner annotation
      property implementation reported by the release architecture guards.
