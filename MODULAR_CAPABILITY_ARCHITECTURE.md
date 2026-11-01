# ROZT modular capability architecture

**Status:** proposed target architecture and migration checklist
**Scope:** ROZT crates, server, browser UI, desktop host, jobs, data sources, renderers, and
overlays
**Non-goal:** runtime-loaded native plugins or a stable third-party ABI

This document defines how ROZT should become modular without making correctness depend on dynamic
dispatch, duplicated registries, or UI component lifetimes. It is deliberately actionable: each
boundary has an owner, a registration model, invariants, and migration gates.

## 1. Architectural rules

1. **Domain types and operations are GUI-independent.** Dataset identity, cameras, view state,
   label selection, gates, job lifecycle, publication, cancellation, source addressing, render
   requests, and cache keys must not depend on Leptos signals or components.
2. **State transitions have one owner.** A component, route, background task, or plugin may request
   an operation; it may not reproduce the operation's state machine.
3. **Leptos components are thin adapters.** They render immutable projections, translate events to
   typed commands, and subscribe to service results. They do not own authoritative resources,
   interpret wire JSON, or implement retry/cancellation/publication logic.
4. **Resources are service-owned and shared.** Decoded chunks, plane tiles, label data, prepared
   scenes, GPU allocations, dataset metadata, and in-flight requests belong to keyed services. A
   pane leases a resource; closing or replacing a pane releases the lease, not the shared content.
5. **Capabilities are statically registered.** Built-ins are ordinary Rust implementations placed
   in compile-time registries. Cargo features decide what is installed. There is no dynamic library
   loading and no stringly typed service locator.
6. **Persistence remains readable when a capability is absent.** A job, pane, overlay, or source
   whose implementation is not compiled in is represented as unavailable, not corrupted, lost, or
   silently reinterpreted.
7. **Identifiers name semantic authority.** Cache, request, session, publication, and selection keys
   include the source/server authority, dataset revision, and operation-specific generation needed
   to prevent cross-dataset or stale-result reuse.
8. **Registries describe; services decide.** Descriptors expose IDs, schemas, compatibility, and
   factories. Admission, authorization, concurrency, lifecycle, cleanup, and cache ownership remain
   in central services.

## 2. Current evidence and pressure points

The workspace already has good foundations:

- the server has job definition descriptors and a static built-in definition list;
- `BatchBackend` separates job lifecycle from local execution and can admit a future SLURM backend;
- filesystem capabilities and access policy centralize much of local-path confinement;
- render planning, prepared-scene building, Palace service, and source chunk service are recognizable
  service boundaries;
- the UI has dataset resource pools, plane caches, render identity, request authority, and session
  modules rather than only component-local effects;
- endpoint contracts and protocol crates provide typed boundaries.

The remaining structure is nevertheless too flat and makes ownership difficult to audit:

| Area | Current evidence | Target |
|---|---:|---|
| `newvolim-server` | about 64k Rust LOC; `job_store.rs` and `job_store/store.rs` are each about 4.5k lines; `main.rs` about 4k; `job_runner.rs` about 3.5k | small bootstrap plus domain services and adapters |
| `newvolim-io/src/lib.rs` | about 3.7k lines containing local/HTTP/S3 stores, policy, metadata, transforms, timelines, and pyramid work | source capabilities plus independent metadata/transform modules |
| `newvolim-render/src/lib.rs` | about 3.9k lines containing composition, admission, residency, overlays, picking, and contracts | renderer-neutral domain plus registered backends/overlay producers |
| `newvolim-api-contracts/src/endpoint.rs` | about 2.8k lines | endpoint families with one shared declaration mechanism |
| `newvolim-wgpu-frame/src/main.rs` | about 2.9k lines | library renderer plus thin executable adapter |
| `newvolim-ui/src/app/` | many stores and components under one broad module | GUI-independent application services separated from Leptos adapters |

Small cohesive crates such as `newvolim-cache` and `newvolim-assistant-protocol` are not a problem
merely because they are small. Conversely, a large file is not fixed by mechanically creating a
crate for each struct. The ownership rules below determine the boundary.

## 3. Layer model

Dependencies point inward:

```text
Leptos / Axum / CLI / Tauri adapters
                 |
          application services
       commands, queries, projections
                 |
       domain models + state machines
                 |
 ports: source, repository, renderer, backend
                 |
  local/HTTP/S3/SQLite/WGPU/Palace adapters
```

### 3.1 Domain layer

The domain layer contains values and deterministic rules:

- authority-qualified dataset and object identities;
- camera, plane, viewport, timepoint, channel, LUT, and placement models;
- annotation, label, selection, gate, measurement, and landmark models;
- job definition ID/version, lifecycle state, cancellation state, artifact and publication plans;
- source asset identity, revision, range, and capability requirements;
- renderer-neutral scene, layer, overlay, picking, and render receipt contracts;
- transition functions and validation that do not perform IO.

It must compile for native and, where relevant, `wasm32-unknown-unknown`. It does not import Leptos,
Axum, SQLite, filesystem paths as ambient authority, WGPU, Palace, or process spawning.

### 3.2 Application services

Services own operations and mutable state machines:

- `DatasetService`: open/close/revision/metadata and dataset invalidation;
- `ViewSessionService`: pane-independent camera and view state, bookmarks, and linked navigation;
- `ResourceService`: in-flight de-duplication, cache admission, leases, and eviction;
- `RenderService`: planning, progressive generations, cancellation, receipts, and presentation;
- `OverlayService`: compatible overlay discovery, load, style, selection, and invalidation;
- `JobCoordinator`: validate, admit, submit, reconcile, cancel, retry, and terminalize;
- `PublicationCoordinator`: reserve identities, move/install artifacts, update catalog, and recover;
- `CleanupCoordinator`: execute only proven cleanup manifests under explicit capabilities;
- `AuthService`: users, sessions, scope/capability issuance, and credential versions;
- `CatalogService`: scan generations, identity index, metadata index, and publication invalidation.

Services depend on narrow ports and registries. A service may own an actor/task, but externally it
exposes typed commands, snapshots, and subscriptions rather than its internal locks or signals.

### 3.3 Adapters

- Axum routes decode a contract, authorize it, call one service method, and encode its result.
- Leptos stores bind service snapshots to signals and dispatch typed commands.
- Components contain layout and interaction wiring only.
- CLI binaries parse arguments and construct the same service graph.
- SQLite, filesystem, HTTP, S3, WGPU, Palace, local processes, and later SLURM implement ports.

No adapter is allowed to mutate a domain repository and an external resource independently. Such
multi-resource work belongs to a coordinator with an explicit recovery protocol.

## 4. Crate policy

Create a crate only when at least one of these is true:

1. it must compile for a different target or dependency envelope (for example browser-safe core
   versus native server adapters);
2. it is consumed independently by multiple workspace packages;
3. it needs an enforceable dependency direction that internal visibility cannot provide;
4. it is a separately useful, cohesive library with a stable public contract;
5. it needs a materially different feature/build matrix.

Use an internal module when the code:

- has one owner and one consumer;
- changes with its parent service;
- exists only to split implementation size;
- would require exposing internals solely to cross a crate boundary.

Rules of thumb:

- Prefer one principal stateful struct per file. Its small request/result/helper types and tightly
  owned nodes may stay with it.
- Prefer inherent methods for behavior owned by that struct. Keep free functions for pure domain
  transformations, trait adapters, constructors that cannot naturally belong to a type, and
  framework-required Leptos/Axum entry points.
- Public surface is intentional. Default to private, then `pub(super)` or `pub(crate)`. Use `pub`
  only for a real crate contract.
- No handwritten file may exceed 5,000 lines. The migration target is substantially below that;
  5,000 is a CI ceiling, not a design objective.
- Do not retain empty or non-workspace crate directories. The current stale
  `crates/newvolim-label-edit/src` should either become an intentional workspace package or be
  removed after confirming it has no external role.

Initial crate direction should remain conservative. First extract internal modules. A later crate
split is justified only after the module API is small and has at least two consumers or a target
boundary.

## 5. Target directory and module structure

Names are targets, not a mandate to move every file in one patch.

```text
crates/
  newvolim-domain/                 # only if shared core extraction proves worthwhile
    src/{dataset,view,overlay,job,render,source}.rs
  newvolim-application/            # only if native/wasm sharing justifies a crate
    src/{dataset,view,resource,render,overlay}.rs

  newvolim-server/src/
    bootstrap/
      mod.rs                       # configuration and dependency assembly only
      registry.rs                  # constructs installed static registries
    auth/
      model.rs
      service.rs
      repository.rs
      sqlite.rs
      routes.rs
    catalog/
      model.rs
      service.rs
      scanner.rs
      identity_index.rs
      metadata_index.rs
      move_coordinator.rs
      routes.rs
    jobs/
      model.rs
      registry.rs
      admission.rs
      coordinator.rs
      repository.rs
      sqlite.rs
      runtime.rs
      publication.rs
      cleanup.rs
      recovery.rs
      routes.rs
      definitions/
        convert.rs
        sam.rs
        cellpose.rs
        stardist.rs
        bead_distance.rs
        registration.rs
        movie.rs
    backends/
      registry.rs
      local.rs
      slurm.rs                     # later, feature-gated
    sources/
      registry.rs
      local.rs
      http.rs
      s3.rs
    rendering/
      registry.rs
      service.rs
      planning.rs
      resources.rs
      routes.rs
      palace.rs
      portable.rs
    overlays/
      registry.rs
      service.rs
      labels.rs
      objects.rs
      annotations.rs
      tracking.rs

  newvolim-ui/src/
    domain/                        # or imports from a shared domain crate
    services/
      dataset.rs
      view_session.rs
      resource_pool.rs
      rendering.rs
      overlays.rs
      jobs.rs
      catalog.rs
    adapters/
      http.rs
      websocket.rs
      webgl.rs
      webgpu.rs
    components/
      catalog/
      viewer/
      jobs/
      analysis/
      ribbons/
      sidebars/
```

Avoid mirrored server/UI implementations of the same state transition. Shared deterministic rules
belong in a browser-compatible crate; server-only IO remains behind a protocol and server service.

## 6. Static capability registries

Every registry has these properties:

- one canonical installed instance in the application graph;
- stable typed IDs and explicit schema/version;
- duplicate ID rejection during startup or a compile-time construction test;
- deterministic iteration order for UI and tests;
- descriptor lookup separated from runtime instance ownership;
- no `Any` downcasts in normal operation;
- no hidden fallback from one semantic capability to another.

Registration may initially use explicit arrays and `#[cfg(feature = ...)]` entries. A macro is
acceptable when it generates the descriptor, registration, and parity tests from one declaration.
Do not add `inventory`, dynamic linking, or filesystem plugin discovery merely to avoid writing the
static list.

### 6.1 UI capability registry

UI capabilities describe panes, tools, ribbons, inspectors, and commands while leaving component
state in shared services.

```rust
trait UiCapability {
    fn descriptor(&self) -> &'static UiDescriptor;
    fn is_available(&self, context: &UiContextSnapshot) -> Availability;
    fn mount(&self, props: UiCapabilityProps) -> AnyView;
}
```

`UiDescriptor` contains stable ID/version, placement classes, required domain capabilities,
keyboard command IDs, and optional feature ownership. `mount` receives service handles and stable
pane identity; it must not create its own dataset/cache authority. Layout presets refer to stable
capability IDs. An unavailable persisted pane shows a compact unavailable card and preserves its
opaque settings for later restoration.

The registry does not decide authorization or dataset compatibility by itself. It asks the
corresponding services and consumes typed availability reasons.

### 6.2 Job definition registry

Build on the existing definition descriptor and macro rather than creating a second system.

```rust
trait JobPlugin {
    fn descriptor(&self) -> &'static JobDescriptor;
    fn decode_payload(&self, value: SchemaValue) -> Result<TypedJobPayload, ContractError>;
    fn compatibility(&self, request: &JobInputs, catalog: &CatalogSnapshot)
        -> Compatibility;
    fn execution_plan(&self, admitted: &AdmittedJob) -> Result<ExecutionPlan, JobError>;
    fn publication_plan(&self, result: &JobResult) -> Result<PublicationPlan, JobError>;
    fn cleanup_plan(&self, admitted: &AdmittedJob) -> CleanupPlan;
}
```

The plugin interprets its payload and declares plans. It does not write lifecycle state, spawn work
outside the backend, publish files, delete artifacts, or mutate the catalog. `JobCoordinator`,
`PublicationCoordinator`, and `CleanupCoordinator` own those operations.

Persist `{definition_id, definition_version, payload_schema, payload}`. Installed-registry lookup is
the only dispatch path for preview, admission, execution, retry, result decode, publication, and
cleanup; parity tests ensure none has a private switch statement.

### 6.3 Compute backend registry

Retain and narrow `BatchBackend` as the execution port. Register factories for `local`, and later
`slurm`:

```rust
trait ComputeBackendPlugin {
    fn descriptor(&self) -> &'static BackendDescriptor;
    fn submit(&self, execution: AuthorizedExecution) -> Result<BackendHandle, BackendError>;
    fn observe(&self, handle: &BackendHandle) -> Result<BackendObservation, BackendError>;
    fn cancel(&self, handle: &BackendHandle) -> Result<CancelReceipt, BackendError>;
    fn recover(&self, handle: &BackendHandle) -> Result<BackendObservation, BackendError>;
}
```

The coordinator supplies an already-authorized execution and records durable intent before calling
the backend. Backend implementations do not choose output roots, publication identities, cleanup
scope, or user visibility.

### 6.4 Dataset source registry

Local, HTTP, and S3 are source plugins over a shared bounded asset interface:

```rust
trait DatasetSourcePlugin {
    fn scheme(&self) -> SourceScheme;
    fn capabilities(&self) -> SourceCapabilities;
    fn open(&self, authorized: AuthorizedSource) -> Result<Arc<dyn DatasetSource>, SourceError>;
}

trait DatasetSource {
    fn authority(&self) -> SourceAuthority;
    fn stat(&self, asset: &AssetKey) -> Result<AssetRevision, SourceError>;
    fn read_range(&self, request: BoundedRangeRequest) -> Result<Bytes, SourceError>;
    fn list(&self, prefix: &AssetKey, limit: ListLimit) -> Result<ListPage, SourceError>;
}
```

Mutation capabilities (`write`, `atomic_rename`, `delete`) are separate traits so a read-only source
cannot accidentally satisfy publication APIs. Local filesystem implementations retain
descriptor-confined resolution. Source authority and revision participate in every resource key.

OME-NGFF interpretation is not a source plugin: it is a format/domain service operating on a
`DatasetSource`. This prevents local/HTTP/S3 copies of metadata parsing and pyramid rules.

### 6.5 Renderer registry

Renderer plugins consume one admitted, renderer-neutral request and produce a typed receipt:

```rust
trait RendererPlugin {
    fn descriptor(&self) -> &'static RendererDescriptor;
    fn admit(&self, request: &RenderRequest, resources: &ResourceSnapshot)
        -> RenderAdmission;
    fn render(&self, admitted: AdmittedRender, resources: RenderResources)
        -> RenderTask;
}
```

Descriptors declare target (browser/native/server), dimensionality, attachments, page/texture
limits, and supported composition semantics. Planner selection is explicit; a failure is reported
against that plan and cannot silently change depth, LOD, overlay, or coordinate semantics.

Palace, portable WGPU, client WebGPU, and 2D WebGL may be separate implementations while sharing
camera, layer, LUT, source-plan, overlay, and receipt contracts. Cache ownership remains outside the
renderer instance so switching panes or backends does not discard source content.

### 6.6 Overlay registry

Overlay plugins produce renderer-neutral primitives or typed label-volume inputs:

```rust
trait OverlayPlugin {
    fn descriptor(&self) -> &'static OverlayDescriptor;
    fn discover(&self, dataset: &DatasetSnapshot) -> Vec<OverlayBinding>;
    fn load(&self, request: OverlayRequest, resources: &ResourceServices) -> OverlayTask;
}
```

Labels, objects/measurements, annotations, tracking/lineage, landmarks, and vessel graphs may use
different storage adapters but share selection, styling, visibility, revision, and render contracts.
The registry must not turn every row/object into a Leptos component. Large sets remain batched
resources rendered through Canvas/WebGL/WebGPU.

## 7. Service-owned resources and pane sharing

Pane-local ownership caused avoidable reloads, stale completions, and divergent behavior. The
resource model is:

```text
Application resource service
  DatasetSessionKey(authority, dataset, revision)
    metadata snapshot
    source/chunk cache
    decoded plane/volume resources
    label/object resources
    prepared render resources
    in-flight operation table
      -> leased by pane A
      -> leased by pane B
      -> leased by analysis preview
```

Requirements:

- A pane has a stable `PaneId` and a per-operation `RequestGeneration`.
- In-flight de-duplication keys the actual immutable work, not the pane. Subscribers attach their
  generation and independently reject stale presentation.
- Cancellation removes a subscriber; shared work is cancelled only when no subscriber or retained
  cache interest remains.
- A completion inserts data under its source identity/revision, then notifies subscribers. It may be
  presented only if the subscriber's current request still matches.
- Channel styling and LUT changes do not invalidate raw decoded pixels or labels.
- Dataset close releases leases. Eviction policy, quotas, and GPU destruction are service work.
- Multiple XY panes, orthogonal panes, analysis previews, and 3D renderers reuse the same source and
  decoded resources where their semantic keys match.
- Leptos signals may mirror resource snapshots but must not contain the only strong owner of a cache
  entry or in-flight task.

## 8. Feature gates

Feature gates remove implementations, not domain variants or persisted decoding support.

Suggested server features:

```text
default = [backend-local, source-local, renderer-palace, renderer-portable,
           job-convert, job-movie, job-registration]

backend-local
backend-slurm
source-local
source-http
source-s3
renderer-palace
renderer-portable
renderer-wgpu
job-convert
job-sam
job-cellpose
job-stardist
job-bead-distance
job-registration
job-movie
overlay-labels
overlay-objects
overlay-tracking
overlay-landmarks
```

Rules:

- A feature-gated registry entry is added in one bootstrap registry file.
- Domain IDs and persisted envelope types are always compiled where their records may be read.
- Routes are either absent with the capability or return a typed unavailable response; they never
  advertise a definition that admission cannot execute.
- The UI obtains installed capability descriptors from a typed server endpoint and intersects them
  with its own compiled capabilities.
- `default`, `minimal`, and `all-features` configurations must each have an explicit release build
  target. Do not rely solely on the default configuration.

## 9. Persisted unavailable-capability behavior

Absence is a first-class state:

```rust
UnavailableCapability {
    kind,
    id,
    persisted_version,
    reason: NotCompiled | Disabled | VersionUnsupported | TemporarilyUnavailable,
}
```

### Jobs

- Loading a persisted job with an uninstalled definition/backend retains its lifecycle and opaque
  payload/result bytes.
- It is projected as `UnavailablePlugin`, with the exact ID/version and reason.
- It cannot be retried, published, or cleaned through guessed behavior.
- Cancellation of already running external work uses the persisted backend identity. If that backend
  is absent, the job remains explicitly `CancellationUnavailable` and requires an administrator or
  restored backend; it is not marked cancelled.
- Re-enabling the same compatible capability permits normal reconciliation.

### UI layouts, renderers, overlays, and sources

- Persisted pane/layout settings keep the unknown capability envelope and display a placeholder.
- Overlay styling remains stored even when its implementation is absent.
- A renderer or source missing at startup produces an unavailable reason, not a semantic fallback.
- Unknown newer payload fields remain opaque and round-trip when the envelope version permits it.

No code may classify an absent capability as a missing dataset, corrupt job, lost process, or empty
overlay merely because lookup returned `None`.

## 10. Transaction and concurrency ownership

Modularity must reinforce correctness rather than split a transaction across plugins.

- `JobRepository` owns durable job records and compare-and-transition operations.
- `JobCoordinator` is the only lifecycle writer.
- `PublicationCoordinator` owns reservation, staging, install, catalog commit, and recovery.
- `CleanupCoordinator` consumes a persisted bounded manifest and explicit delete capability.
- `CatalogService` publishes immutable generations; readers never observe half a refresh.
- `UploadService` owns reservations, quotas, leases, finalization, and deletion exclusion.
- `AuthService` owns session/capability issuance and credential-version invalidation.

Filesystem plus SQLite operations use a durable intent/state protocol; a plugin cannot make them
atomic by convention. Every cross-store coordinator defines states, idempotent transitions, crash
recovery, and what the API reports after the external commit point.

Background reconciliation has durable retry ownership. Logging a failed terminal transition and
letting the task exit is not a valid terminalization strategy.

## 11. Migration phases

Each phase should be reviewable and keep behavior stable unless it explicitly changes a contract.

### Phase 0 — characterize and freeze contracts

- Record current registry contents, routes, job definitions, source schemes, renderer plans, overlay
  types, and persisted envelopes.
- Add parity tests proving preview/admission/dispatch/publication/cleanup resolve through the same job
  definition.
- Add authority/revision and stale-completion invariant tests before moving ownership.

### Phase 1 — mechanical module extraction

- Split oversized files without redesigning behavior.
- Preserve public paths temporarily through explicit re-exports.
- Move complete structs plus inherent impls when cohesive; split impl methods only from an approved
  extraction plan.
- Introduce the target directories inside existing crates before creating new crates.

### Phase 2 — canonical registries

- Wrap existing job definitions and `BatchBackend` in canonical registry facades.
- Introduce source, renderer, overlay, and UI descriptor registries from the existing switches.
- Delete duplicate switches only after parity tests show registry coverage.
- Make startup reject duplicate IDs and report installed capability versions.

### Phase 3 — service ownership

- Extract `JobCoordinator`, `PublicationCoordinator`, `CleanupCoordinator`, `CatalogService`, and
  render/resource services.
- Make repositories private to their owning service.
- Replace route/component multi-step workflows with one typed service command.
- Define durable cross-store transition protocols and recovery.

### Phase 4 — thin UI adapters and shared resources

- Move GUI-independent view/session/request/cache logic out of Leptos component modules.
- Give all panes leases into the same authority-qualified resource services.
- Make components consume projections and dispatch commands only.
- Verify tab switches, alternate layouts, analysis preview, and multiple views retain resources and
  do not share stale presentation state.

### Phase 5 — feature gates and unavailable states

- Gate registration entries and implementations.
- Add unavailable projections for every persisted capability kind.
- Remove exhaustive assumptions such as `BuiltinJobDefinition::ALL` from persistence/recovery.
- Verify records produced by an all-feature build remain inspectable under a minimal build.

### Phase 6 — crate extraction where justified

- Measure module consumers and target requirements.
- Extract browser-compatible domain/application crates only when the internal module APIs have
  stabilized.
- Keep server coordinators with their native repositories/adapters unless another binary genuinely
  needs them.
- Enforce dependency direction with crate graph tests or `cargo metadata` checks.

### Phase 7 — remove compatibility scaffolding

- Remove temporary re-exports and characterized legacy paths.
- Make visibility minimal.
- Enforce line ceiling and forbidden-dependency checks in CI.
- Update architecture inventory and close every temporary exception explicitly.

## 12. `rust_refactor` use

The refactor tool is used for mechanical movement, not for deciding ownership.

Required workflow:

1. Run coupling/discovery on the source file to report top-level items, inherent impl members,
   references, shared mutable state, SCCs, and dependency closures.
2. Review a checked-in or auditable extraction specification naming semantic items and destination
   modules. Do not select raw line ranges.
3. Use `extract-module`/move-module-file support to create destination files, move complete items,
   update imports and visibility, and preserve temporary public paths by re-export where required.
4. For a principal struct, move the struct, its private helper types, and its inherent/trait impls
   together. Use member-level movement only when methods clearly belong to distinct services and the
   tool proves all references.
5. Apply transactional file create/edit/delete with source hashes and rollback on any conflict.
6. Run formatting and the smallest relevant **release-profile** compile after a batch, then native
   and wasm boundary checks at phase gates.

The tool must refuse ambiguous macro-generated items, path-sensitive `include!`/location macros,
unresolved references, partial trait impl moves, or moves whose visibility cannot be proven. Leptos
proc macros require compiler verification even when semantic analysis succeeds.

Useful tool reports for this migration:

- candidates for whole-struct-plus-impl extraction and resulting LOC;
- free functions that can become inherent service methods;
- items that can become private/`pub(super)`/`pub(crate)`;
- modules whose only consumer is their parent;
- cross-module writes to fields that should be service-private;
- files/directories that contain only one trivial forwarding module;
- public re-exports that remain after their migration phase.

## 13. Verification and build matrix

All Cargo commands in this repository use release profiles per repository policy.

### Fast checks per extraction batch

- format changed Rust files;
- release-check the directly affected library crate;
- run registry uniqueness/parity tests when a registry changes;
- run module-size and visibility reports.

### Phase-gate matrix

| Configuration | Native server | UI wasm | Purpose |
|---|---:|---:|---|
| minimal local/source only | yes | where UI applies | proves no implicit default capability |
| default features | yes | yes | supported deployment |
| all features | yes | yes for browser-compatible features | registry completeness and feature interactions |
| no default features + selected single capability | selected samples | selected samples | catches missing dependency declarations |

### Required invariant tests

- every registered capability ID/version is unique and deterministic;
- every advertised job can be previewed, admitted, dispatched, recovered, published, and cleaned by
  the same plugin descriptor;
- absent persisted plugins produce `UnavailableCapability` and round-trip their envelopes;
- two panes requesting the same immutable resource share work but reject each other's stale
  presentation generations;
- source authority/revision prevents cross-server and cross-revision cache reuse;
- closing one pane does not cancel or evict content leased by another;
- local/HTTP/S3 implementations produce identical NGFF domain metadata for the same bytes;
- a read-only source cannot be passed to publication or cleanup;
- renderer selection never silently changes requested semantics;
- filesystem/SQLite crash points recover each coordinator state idempotently;
- cancellation and terminalization retry after transient repository/filesystem failures;
- minimal builds can list and inspect jobs/layouts created by all-feature builds;
- Leptos components do not become sole owners of dataset resources or background tasks.

## 14. Audit checklist for each migrated capability

- [ ] Stable ID and schema/version are documented.
- [ ] One registry is the only lookup/dispatch path.
- [ ] Domain values contain no framework types.
- [ ] State transitions belong to one service/state machine.
- [ ] Adapter cannot directly mutate repository plus external resource.
- [ ] Authorization and confinement happen before capability invocation.
- [ ] Cache/resource keys include required authority and revision.
- [ ] In-flight work has bounded admission, cancellation, and stale-result handling.
- [ ] Persisted missing implementation has an explicit unavailable projection.
- [ ] Feature-off build compiles and does not advertise the capability.
- [ ] Feature-on registry uniqueness and parity tests pass.
- [ ] UI component is a projection/command adapter, not the resource owner.
- [ ] Visibility is minimal and temporary re-exports are tracked.
- [ ] File size and one-principal-struct guidance are satisfied or exception documented.

## 15. Definition of done

This architecture migration is complete when:

1. registries are the sole discovery and dispatch authorities for UI extensions, jobs, compute
   backends, sources, renderers, and overlays;
2. domain operations and state machines compile independently of Leptos/Axum adapters;
3. caches and in-flight resources are service-owned and demonstrably shared across panes;
4. job/publication/cleanup/catalog workflows each have one coordinator and crash-recovery tests;
5. persisted data remains inspectable when its implementation is not compiled;
6. minimal/default/all-feature release builds and the native/wasm matrix pass;
7. oversized flat modules have been mechanically split along reviewed ownership boundaries;
8. public visibility, duplicate switches, temporary re-exports, and legacy paths have been removed or
   explicitly tracked with an owner and removal condition.
