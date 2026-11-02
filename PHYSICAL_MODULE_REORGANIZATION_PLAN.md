# Physical module reorganization plan

Status: active. Tooling and server-root prerequisites were completed on 2026-11-02; namespace and
ownership migration is in progress under the goal created for this plan.

Progress checkpoints:

- [x] Commit the reviewed plan.
- [x] Add and release-test workspace-wide, explainable `struct-impl-scatter-stats`.
- [x] Add and release-test transactional `relocate-module-tree` with rollback.
- [x] Harden relocation preflight against depth-sensitive `super::` paths and visibility.
- [x] Add and release-test transactional `extract-field-group` ownership extraction.
- [x] Add and release-test reviewed `move-methods-to-field-owner` migration with explicit parent
      context support.
- [x] Add and release-test semantic `remove-unused-parameters` caller cleanup.
- [x] Add and release-test explainable field co-usage clustering for large-struct split discovery.
- [x] Record the complete Session implementation ownership inventory.
- [x] Replace the server crate-root `include!("main.rs")` with an ordinary `lib.rs`.
- [x] Complete the first production semantic relocation (`sam_routes` to `sam/routes`).
- [x] Finish server application/storage separation and namespace relocation.
- [ ] Finish the Session ownership overhaul and capability adapters.
- [ ] Normalize portable, protocol, residency, I/O, UI, app, and tool layouts.
- [ ] Remove forwarding facades and dependency bags.
- [ ] Pass the final release matrices and three clean parallel audits.

This plan follows the modular-capability refactor. That work improved correctness, typed
capability dispatch, feature gating, recovery, and ownership boundaries, but it deliberately did
not finish the physical file and namespace reorganization. Much code therefore remains in its
original crate-root or mega-file location.

## 1. Governing rules

### 1.1 `impl Session` is not itself a defect

An inherent `Session` method is appropriate when the operation genuinely belongs to the session
lifecycle or coordinates several session-owned capabilities. Examples include:

- opening, activating, replacing, or closing a dataset workspace;
- attaching a request to the current session/workspace generation;
- coordinating several domain services for one user action;
- projecting a result into session-owned presentation state;
- cancelling work when the session or pane that owns it is retired.

The deciding question is not whether code is written as `impl Session`. The questions are:

1. Does the operation require the session's identity or lifecycle?
2. Is `Session` the authoritative owner of the state being mutated?
3. Is the method mainly coordination, rather than an implementation of one subsystem?
4. Can the scientific/domain operation beneath it be tested without constructing Leptos state?

Keep cohesive session orchestration as inherent methods, and organize its implementation into
concern-specific modules such as `application/session/render.rs` or
`application/session/navigation.rs`.

Extract a separate owner only when a session method instead:

- implements an independently meaningful algorithm or reducer;
- owns a cache, persistence protocol, transport state machine, or long-running worker;
- uses `Session` mainly as a service locator for unrelated fields;
- has a lifetime or cancellation boundary different from the session;
- is shared outside session-driven UI workflows;
- or cannot be tested without browser/Leptos plumbing despite not intrinsically requiring it.

Possible extracted types include `RenderController`, `MeasurementController`, or
`AnnotationController`, but these are outcomes of the ownership analysis, not mandatory wrappers.
Do not introduce a controller that merely forwards every call back to `Session`.

### 1.2 Organize by ownership, not line count alone

- Prefer one substantial owner per file.
- Keep small record types, node types, errors, commands, and snapshots beside the owner that uses
  them.
- Do not impose one file per tiny wire DTO.
- Split files when they combine separate lifecycles, dependency directions, capabilities, or test
  authorities.
- A directory should represent a real module family. Avoid a root mega-file plus a directory with
  only one token child.
- Data/domain operations must not depend on Axum, Leptos, `web_sys`, or filesystem route adapters.
- Presentation and transport adapters may depend inward on application/domain modules, never the
  reverse.

### 1.3 Preserve stable contracts during moves

- Wire schema, persisted IDs, route contracts, and external crate paths change only deliberately.
- Keep audited root re-exports where they are a stable public API, not as an internal compatibility
  facade.
- Internal callers must move to the canonical owner rather than relying indefinitely on re-exports.
- All refactor verification uses release profiles.

## 2. Work required before the broad physical move

### 2.1 Normalize the server crate root

`crates/newvolim-server/src/lib.rs` currently uses `include!("main.rs")`. The included `main.rs` is
actually the 2,460-line library/composition root and contains unrelated CLI, HTTP, catalogue,
render, SAM, plate, socket, and telemetry types.

Before moving server feature families:

1. Extract the crate-root models into real owners:
   - `cli/{args,commands}.rs`
   - `http/{contract_router,response,error}.rs`
   - `config/{registry,catalog_source}.rs`
   - `render/{model,dispatch,completion,telemetry}.rs`
   - `catalog/{snapshot,classification}.rs`
   - `sam/model.rs`
   - `plates/model.rs`
2. Make `lib.rs` an ordinary module root.
3. Remove `include!("main.rs")`.
4. Keep binary entry points as thin calls into the library.
5. Add a structural check forbidding production `include!` as a crate-root substitute.

This is the highest-priority prerequisite because the include-based global namespace makes every
subsequent module move harder to reason about and harder for semantic tooling to understand.

### 2.2 Separate application/storage logic from server route grab-bags

Refactor these before moving them wholesale:

- `dataset_api.rs` currently combines annotations, metadata, browser scene/chunk operations,
  image-group mutations, overlays, and health checks.
- `catalog_routes.rs` combines Axum handlers with catalogue service logic, filesystem traversal,
  directory creation, move transactions/recovery journals, plates, scans, and persistence.
- `render_routes.rs` combines HTTP, WebSocket lifecycle, supersession, dispatch, scene preparation,
  refinement, and validation.

Target ownership:

```text
server/src/
  http/
    health.rs
  datasets/
    annotations/{service,routes}.rs
    metadata/{service,routes}.rs
    image_group/{service,routes}.rs
  catalog/
    service.rs
    routes.rs
    directories.rs
    move_transaction.rs
    plates.rs
    scan.rs
    persistence.rs
  render/
    routes.rs
    socket.rs
    dispatcher.rs
    frame_service.rs
    refinement.rs
    validation.rs
    source_chunks.rs
```

Route modules should decode/encode transport contracts and invoke application services. Move
transactions, recovery journals, scan coordination, and render scheduling must have non-Axum
owners.

### 2.3 Clarify feature-store and job-store authorities

The present `feature_store.rs` + `feature_store/` and `job_store.rs` + `job_store/` layouts are
partial extractions. Before their namespace move:

```text
features/
  service.rs
  cache.rs
  discovery.rs
  labels/{model,edits,segment_map}.rs
  objects/{model,table,io,measurements}.rs
  review/{model,gates}.rs
  tracking/

jobs/
  model/
  definitions/
  repository/
  scheduler/
  execution/
  publication/
  leases/
```

`FeatureStore` and `JobStore` may remain useful composition services. They should not also be the
implicit owner of every model, cache, algorithm, persistence rule, and transport operation.

### 2.4 Overhaul the distributed `Session` implementation

`Session` is one concrete struct, but its 27 inherent implementation blocks are currently spread
across 26 files. Feature modules can silently add methods to the global workspace object, which
makes its effective API and responsibility difficult to discover or constrain. Although multiple
inherent impl blocks are valid Rust, this distribution is not an acceptable final ownership model.

All inherent `impl Session` blocks must move under one explicit `application/session/` module
family. Feature, view, transport, and store modules must not add inherent methods to `Session`.
Add a structural check enforcing that rule.

Classify the existing methods in:

- `app/services/session_render.rs`;
- `features/measurements/session.rs`;
- `features/annotations/session.rs`;
- `features/jobs/session.rs`;
- the base `services/session.rs`.

For each cohesive group, choose one of three outcomes:

1. **Keep as session orchestration**, but move the impl into a clearly named
   `application/session/` module.
2. **Delegate to an existing domain/application owner**, leaving a thin session method where it
   improves the UI call site.
3. **Extract a new owner** only where state, lifetime, reuse, or testing demonstrates independent
   ownership.

Scientific reducers, cache policy, serialization, request admission, and retry state must remain
headless. Leptos signals, DOM/canvas operations, browser sockets, and clipboard access belong in
adapters or presentation modules.

Target structure:

```text
application/session/
  mod.rs              # Session composition and deliberately small public interface
  lifecycle.rs        # open, activate, replace, close and cancellation
  requests.rs         # workspace generations and stale-response admission
  navigation.rs       # session-owned focus/time/pane coordination
  render.rs           # orchestration over render services/adapters
  annotations.rs      # orchestration over annotation services
  measurements.rs     # orchestration over measurement services
  jobs.rs             # orchestration over job application services
  capabilities.rs     # feature availability and unavailable projections
```

The overhaul must also:

- generate an inventory of every existing method and its chosen owner before moving code;
- remove feature-off `impl Session` stubs in favor of capability adapters selected at composition;
- replace feature-to-session backreferences with typed commands or narrow service handles;
- prevent feature modules from accessing unrelated session fields;
- expose immutable projections or narrow commands rather than raw Leptos signal writers;
- keep related inherent impl blocks possible inside `application/session/`, without forcing one
  enormous file;
- add a test that every inherent Session method is defined beneath the canonical session owner;
- document which stores are composed by Session and which have independent lifetimes.

### 2.5 Remove misleading forwarding facades

Audit and remove internal forwarding-only modules and re-exports, including patterns such as:

- `services/plane_cache.rs` forwarding root plane-loading types;
- `services/scene_mutation.rs` forwarding root scene-request types;
- feature modules re-exporting root state owners;
- `app.rs` acting as an internal prelude or dependency bag.

Retain a facade only if it is an intentional stable crate API. Internal code should import the
canonical defining module.

## 3. Refactoring-tool work required

The existing `rust_refactor move-module-file` command safely moves files while preserving their
logical module path. It does not yet support a broad namespace change such as
`crate::catalog_routes` to `crate::catalog::routes`.

Add a transactional `relocate-module-tree` workflow with:

- creation of intermediate destination modules;
- atomic movement of several files or a complete subtree;
- movement/update of module declarations;
- semantic rewriting of resolved `crate::`, `self::`, `super::`, and imported paths;
- support for attributed and `cfg`-controlled declarations;
- explicit handling of public re-exports and stable API compatibility;
- a reviewed manifest containing every source, destination, declaration, and compatibility rule;
- source hashes and rollback for every touched/created/deleted file;
- one selected release verification matrix after the batch, rather than recompilation after every
  file;
- a dry-run report of changed module paths and affected callers.

The tool already has `struct-module-stats` for a selected struct. It resolves that struct's
cross-file inherent impls, trait impls, associated free functions, references, and candidate owner
size. Retain and use it for detailed review of types such as `Session`.

Add a workspace/package-wide `struct-impl-scatter-stats` discovery command. It must find scattered
ownership without requiring the reviewer to know the struct name or definition location first.
For every struct, enum, or union with associated implementations, report:

- the canonical definition path and resolved type identity;
- every inherent and trait impl path, module, line range, method count, and LOC;
- number of distinct files, directories, and module families containing implementations;
- associated free functions strongly tied to the type, using the existing semantic evidence;
- `cfg`/target/feature conditions for definitions and impl blocks;
- visibility, stable re-export paths, and external/workspace callers;
- whether impls sit outside a configured canonical owner prefix;
- same-named but semantically distinct types without conflating them;
- generated/macro-expanded or unresolved cases as explicit uncertainty, not false matches;
- a deterministic scatter score based on file count, directory distance, implementation LOC, and
  cross-owner coupling;
- JSON and CSV suitable for review, sorting, and committing as an audit artifact.

Ranking is a primary purpose of the command. Its default report must sort types from most to least
scattered and support `--top N`. The score must be explainable rather than opaque: emit every raw
component and its weighted contribution. At minimum, consider:

- number of files containing inherent impls;
- number of distinct directories and top-level ownership families crossed;
- module-tree distance from each impl to the type definition or configured canonical owner;
- proportion and absolute LOC of inherent behavior outside that owner;
- number of methods outside the owner;
- dependency/coupling edges introduced by the distributed impls;
- number of feature/target profiles over which the implementations are split;
- whether the distribution crosses domain, application, transport, and presentation layers.

Report both a normalized **scatterness rank** and total implementation size. A very large type kept
within one coherent owner should not rank above a smaller type whose methods cross unrelated
layers merely because it has more lines. Conversely, tiny deliberate extension impls should be
filterable or allowlisted. Each ranked entry must include a short machine-generated explanation,
for example: “27 inherent impl blocks in 26 files across services and 8 feature families; 94% of
method LOC lies outside the definition module.”

The command should support workspace, package, and path scopes; native/WASM and feature profiles;
minimum file/LOC thresholds; and an allowlist for deliberately distributed stable extension
points. A CI/architecture-check mode should reject new impl blocks outside the reviewed owner of a
type. `Session` should become the first regression fixture: the initial report must find all 27
blocks across 26 files, and the final report must find them only beneath `application/session/`.

Also add or retain reports for:

- module coupling and strongly connected components;
- effective visibility and reducible public surfaces;
- files exceeding the production line limit;
- directories containing only one child file;
- internal facade/re-export chains;
- forbidden dependency directions.
- workspace-wide type/impl scattering and canonical-owner violations.

Add a `struct-field-cluster-stats` discovery report before field-owner extraction. It accepts
explicit struct selections or scans every struct above a configurable member-count threshold. For
each candidate it builds a semantic field-to-operation bipartite graph from inherent methods and
typed free-function consumers, then derives a weighted field co-usage matrix. Broad constructors,
formatters, serializers, and other operations touching most fields must be reported and
down-weighted so they do not erase otherwise coherent ownership groups. Reads and writes, cfg
coverage, unresolved references, trait/macro uses, and fields with no observed behavioral use are
kept as explicit evidence.

The report should deterministically propose several candidate partitions using connected
components and a reviewed graph-cut/community heuristic, with cohesion, separation, balance,
bridge-field, and uncertainty scores. Emit the raw operation/field incidence and correlation
matrix in versioned JSON as well as an explainable text ranking. This command discovers likely
boundaries only: it must never select or apply a field split. The human/LLM reviews a candidate and
passes an explicit field list to `extract-field-group`.

### 3.1 Mechanically extracting field groups

Add an `extract-field-group` workflow for large composition structs whose fields already fall into
cohesive ownership/lifecycle groups. This is particularly useful for `Session`, `AppState`, and
store coordinators: it can make an ownership boundary real before or alongside moving behavior.

The reviewed input selects a parent struct, destination owner/type, new parent field name, and an
explicit set of fields. The transaction should:

- create the sub-struct with the selected fields and their relevant visibility/attributes;
- replace the selected parent fields with one field of the new type;
- rewrite resolved field access (`self.field`, typed variables, projections), constructors,
  shorthand initializers, destructuring patterns, and tests;
- preserve evaluation order and report every rewritten construction/access;
- optionally move selected inherent methods in a second reviewed phase when they depend only on
  the extracted field group, rewriting calls from `owner.method()` to `owner.group.method()`;
- hash-guard, format, release-verify, and atomically roll back the whole rewrite.

This cannot be one-size-fits-all. Refuse rather than infer when selected fields participate in
macro token trees, generated code, `offset_of`/layout assumptions, pinning/self-reference, public
struct literals outside the controlled workspace, or ambiguous same-named fields. Serialization
is an explicit boundary: extracting fields changes ordinary Serde shape, so serializable/persisted
parents must either use a reviewed `#[serde(flatten)]` policy with parity tests or be refused.
Derive/default behavior and field visibility must be explicit in the manifest. Compiler
verification remains authoritative for changed borrowing behavior.

Use this command only after the human/LLM ownership decision. It mechanizes a selected boundary;
it does not decide which fields belong together. For ROZT, rank candidate Session groups from the
inventory (request authority/resources, rendering, annotations, measurements, jobs, navigation),
then extract only groups with coherent lifetime and independent test value.

Follow field extraction with two separate mechanical transformations:

1. **`move-methods-to-field-owner`** moves reviewed parent methods onto the extracted sub-struct.
   Accesses to extracted fields become direct `self.field` accesses. Remaining parent dependencies
   become an explicit second argument. The preferred argument is a generated narrow context or
   projection containing only the required sibling capabilities; passing `&Parent` or
   `&mut Parent` is an allowed transitional mode, not the desired final architecture. Call sites
   become `parent.group.method(context, ...)`. The tool must report potential split-borrow
   conflicts and rely on release compilation; for mutable cases it may generate a reviewed parent
   delegator which destructures disjoint fields before calling the new owner. It must never create
   a stored backreference or self-referential parent/sub-struct cycle.
2. **`remove-unused-parameters`** removes parameters made obsolete by that migration and rewrites
   every resolved call site. Refuse trait/extern/ABI methods, public or function-pointer surfaces
   with unknown callers, macro-token calls, ambiguous resolution, and cfg profiles not included in
   verification. Dropped argument expressions must not silently lose side effects or change
   evaluation order: accept proven pure expressions, otherwise preserve reviewed evaluation with
   temporaries in original order or refuse. Support deterministic dry-run/JSON output so several
   cleanup candidates can be applied as one release-verified transaction.

Keep the parent forwarding method only when it is a deliberate public/application command. An
internal delegator that exists solely for migration is tracked debt and must be removed once call
sites use the field owner directly.

## 4. Safe mechanical work that may proceed in parallel

These operations do not need the prerequisite semantic refactors:

1. Normalize populated module families without changing logical paths:
   - `newvolim-portable/src/routes.rs` to `routes/mod.rs`;
   - `newvolim-portable/src/session.rs` to `session/mod.rs`;
   - `newvolim-io/src/source.rs` to `source/mod.rs`.
2. Move inline render and I/O tests out of production roots.
3. Split UI transport `api.rs` by existing route-contract family.
4. Split clearly presentation-only component aggregations:
   - analysis plots, table, histogram, inspector;
   - job list, detail, form, progress, diagnostics;
   - sidebar image/layer/label/object/annotation cards;
   - orthographic pane, input, overlays, and menus;
   - raw-plane canvas, tiles, gestures, and label overlays.
5. Split protocol DTO families while preserving stable root re-exports and schema parity tests.
6. Split residency point/camera/mask/set implementations.
7. Remove empty directories and complete or flatten one-child module families.

## 5. Target high-level structure

### Server

```text
newvolim-server/src/
  lib.rs
  application/
  http/
  auth/
  catalog/
  datasets/
  features/
    annotations/
    labels/
    objects/
    tracking/
    sam/
  jobs/
    model/
    definitions/
    repository/
    backends/
    execution/
    publication/
    leases/
  render/
    frame/
    source_chunks/
    native/
    encoding/
  uploads/
```

### UI

```text
newvolim-ui/src/
  domain/
  application/
    session/
  transport/
  rendering/
  features/
  presentation/
  lib.rs
```

Use a few substantial namespaces rather than many tiny crates. The static capability registries
already provide plugin-like selection without requiring dynamic linking or crate proliferation.

### Portable, protocol, and residency

```text
newvolim-portable/src/
  render/
  session/

newvolim-protocol/src/
  common/
  coordinates/
  sources/
  render/
  labels/
  sam/
  objects/
  tracking/
  jobs/

newvolim-residency/src/
  request.rs
  chunk_cache.rs
  client.rs
  page_assembly.rs
  rays.rs
  points/{camera,marker,mask,set}.rs
```

## 6. Workspace-level cleanup

- Add `newvolim-api-contracts` explicitly to workspace members.
- Decide whether dormant `newvolim-assistant-protocol` is an installed capability or intentionally
  parked; do not leave its status ambiguous.
- Consider grouping `newvolim-desktop` under an `apps/` convention and decode benchmarks under
  `tools/` only if the workspace is ready to change package paths.
- Keep justified small leaf crates such as the shared cache crate; do not merge crates merely for
  having few lines.
- Update `rust_refactor` examples to use release-profile verification exclusively.

## 7. Execution sequence

1. Record the canonical owner and allowed dependency direction for every planned namespace.
2. Normalize the server crate root and remove `include!("main.rs")`.
3. Extract server application/storage logic from route grab-bags.
4. Clarify feature-store and job-store composition authorities.
5. Complete the distributed-Session overhaul in section 2.4: inventory all 27 impl blocks, move
   all retained orchestration beneath `application/session/`, and extract only demonstrated
   independent owners.
6. Remove internal forwarding facades and dependency-bag imports.
7. Implement and release-test `struct-impl-scatter-stats` and `relocate-module-tree` in
   `rust_refactor`.
8. Run type-scatter, coupling/SCC, and visibility reports to finalize atomic move manifests.
9. Perform server namespace moves in reviewed batches.
10. Move UI headless/application/presentation modules by canonical ownership.
11. Normalize portable, protocol, residency, I/O, app, and tool layout.
12. Repeat parallel ownership and organization audits; close every actionable finding.

## 8. Verification and completion criteria

The reorganization is complete when:

- the server library no longer includes its implementation from `main.rs`;
- no production root acts as an unbounded type/import dependency bag;
- route/component modules contain adapter and presentation logic rather than persistence or domain
  state machines;
- session methods are cohesive session orchestration or thin delegates to canonical owners;
- every inherent `impl Session` is located beneath `application/session/`; feature and view
  modules cannot extend the type;
- headless scientific/application logic compiles without Axum, Leptos, or browser dependencies;
- every internal type has one canonical owner and forwarding facades are absent;
- directory structure reflects capability and lifecycle ownership;
- populated module families use consistent `mod.rs` or file-module conventions;
- one-child and empty directories are eliminated unless deliberately justified;
- production files respect the agreed line ceiling, with no unowned exception;
- crate membership and app/tool/library roles are explicit;
- minimal/default/all/selected native and WASM release matrices pass;
- serialization, route, persistence, cache, recovery, and rendering invariants pass;
- final parallel audits find no actionable ownership or organization defect;
- the workspace-wide type-scatter report has no unowned or non-allowlisted distributed
  implementations;
- ROZT and `rust_refactor` are clean and checkpointed.
