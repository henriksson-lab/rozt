# ROZT job launch, cardinality, and derived-output design

Status: first production slice implemented, 2026-10-30. Typed contracts, compatibility endpoints,
principal-scoped durable launch drafts, catalog-to-Jobs handoff, MapEach batches, ordered
registration inputs, cancellation, and bead v2 compact overlays are live. Remaining registry
migration work is tracked here: child admission still uses preflight followed by sequential V1
child creation rather than one transactional manifest commit; collection Reduce and the remaining
MapEach definitions are intentionally not advertised from the catalog until their V2 bindings are
implemented; axes/channel/feature compatibility is not yet exhaustive. This document remains the
design authority for those follow-up migrations.

## Decision summary

1. A job definition declares typed input and output contracts. Dataset pickers and submission use
   the same server-side compatibility implementation.
2. Selecting several datasets and choosing an independent analysis creates a **batch containing one
   durable child job per dataset**. It does not create one job which happens to loop internally.
3. Registration and other reductions are one ordered `N -> 1` job. Zero-input and upload jobs are
   represented explicitly. `N -> N` is reserved for algorithms whose outputs are coupled; ordinary
   fan-out is `MapEach`.
4. The browser hands a selection to the Jobs page through a persisted, principal-scoped launch
   draft identified by an opaque short ID in the URL. A URL never contains a filesystem path or a
   potentially huge list of datasets.
5. Bead-to-epithelium becomes `MapEach` with a derived overlay per image. It reads pixels from the
   source and writes only labels, tables, reports, and provenance. It must not clone the image.
6. Outputs are staged under a job-owned path and become visible through an atomic same-filesystem
   rename. Cancelling removes only unpublished staging/scratch data. Clearing job history never
   deletes a published scientific result.
7. Manifests pin logical dataset IDs and monotonic dataset versions, not absolute paths. The server
   resolves and authorizes paths at use time.

These decisions implement the typed job-registry direction in `docs/audits/ROZT_UNIFICATION_AUDIT.md`, rather
than adding another special case to the current string/JSON dispatcher.

## Evidence from the current implementation

The present protocol cannot describe the requested workflows cleanly:

- `JobSubmission`, `JobManifest`, and `JobSummary` contain one `input_dataset: String`.
- `JobOutputTarget` independently offers `InInputDataset` or `SeparateDataset`; it does not say
  whether that target is scientifically valid for the selected definition.
- `JobStore::submit` special-cases `analysis.bead-layer-distance` to require a separate dataset.
- `prepare_execution_root` clones the entire source for most separate-output jobs. Bead analysis
  then removes/recreates some derived groups in the clone through `prepare_bead_copy`.
- The Bjorn adapter receives one `staging_dataset` and runs its program with that copy as both source
  and destination. Yet its useful results are the `bjorn-*` labels and tables plus `bjorn-report`;
  the intensity pyramid is unchanged.
- Registration and collection smuggle extra images through `additional_input_roots`, while the
  manifest still exposes only the first input.
- Jobs-page selectors repeat job-specific selection logic and IDs. The reusable
  `catalog_choices::image_dataset_choices` is a useful display projection, but cannot express axes,
  channels, features, cardinality, roles, or reasons for incompatibility.
- ROZT already has a suitable small derived-data concept. A Zarr group with
  `{"overlay":{"version":1,"source":"..."}}` is discovered as an overlay; pixels resolve from
  the source image while labels, tables, tracking, and review state resolve from the overlay root.

The expensive bead copy is therefore an execution-model error, not an inherent OME-Zarr
requirement.

## Domain model

### Stable identifiers and versions

Every input is a catalog identity plus a version:

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetInputRef {
    pub dataset_id: DatasetId,
    pub expected_version: DatasetVersion,
    pub role: InputRole,
    pub ordinal: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadInputRef {
    pub upload_id: UploadId,
    pub expected_version: UploadVersion,
    pub file_name: String,
    pub ordinal: u32,
}
```

`DatasetVersion` is the monotonic publication/invalidation version proposed in the unification
audit, not a full rescan-time hash of all chunks. ROZT-created publication increments it. An
external writer must publish immutably or call the invalidation endpoint. `InputRole` is a typed
definition-owned identifier such as `source`, `fixed`, `moving`, or `reference`; it is not inferred
from array order after submission.

### Input contracts and cardinality

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobInputContract {
    None,
    Datasets {
        cardinality: DatasetCardinality,
        requirements: DatasetRequirements,
        roles: DatasetRoleContract,
    },
    Uploads {
        cardinality: CountRange,
        accepted_media_types: Vec<String>,
        accepted_suffixes: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub enum DatasetCardinality {
    /// One independent child job and output plan for every selected image.
    MapEach { selection: CountRange },
    /// Exactly one job consumes the whole ordered selection and creates one result.
    Reduce { inputs: CountRange },
    /// One job consumes all inputs and creates one coupled output per input.
    CoupledMap { inputs: CountRange },
}

pub struct CountRange {
    pub minimum: u32,
    pub maximum: Option<u32>,
}
```

`MapEach { 1..N }` covers bead analysis and other independent segmentation/measurement runs. The
server expands it into child submissions before queueing. `Reduce { 2..N }` covers registration,
merging, and collection construction. A single-image job is simply `MapEach` with a selection
maximum of one when launched directly, while the same definition can usually accept more through
the catalog batch action.

`CoupledMap` is the only `N -> N` form. Use it only when outputs share a global solution and cannot
be retried or interpreted independently—for example, joint normalization whose model is fitted
across all selected images and then materialized once per image. It is not a shortcut for a loop.
Its manifest owns all outputs and publication is all-or-none. No existing ROZT job needs it for the
first migration.

Zero-input tasks use `None` and never appear in a dataset-selection action. Conversion uses
`Uploads`; uploaded files are not fake catalog datasets. A multi-file conversion request normally
expands into independent conversion children, just as `MapEach` does for datasets.

Roles are explicit:

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum DatasetRoleContract {
    Homogeneous { role: InputRole },
    Ordered {
        first: RoleSpec,
        remaining: RoleSpec,
    },
    Named { roles: Vec<RoleSpec> },
}
```

Registration can therefore label a fixed image and one or more moving images. Reordering in the UI
changes `ordinal`; it never silently changes because a catalog was rescanned.

### Dataset requirements and compatibility

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetRequirements {
    pub allowed_kinds: BTreeSet<DatasetKind>,
    pub required_axes: BTreeSet<AxisName>,
    pub forbidden_axes: BTreeSet<AxisName>,
    pub channel_requirement: ChannelRequirement,
    pub required_features: Vec<FeatureRequirement>,
    pub writable_source: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetCompatibility {
    pub dataset_id: DatasetId,
    pub version: DatasetVersion,
    pub eligible: bool,
    pub issues: Vec<CompatibilityIssue>,
    pub resolved: ResolvedDatasetBindings,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "code", rename_all = "camelCase", deny_unknown_fields)]
pub enum CompatibilityIssue {
    MissingAxis { axis: AxisName },
    UnsupportedAxis { axis: AxisName },
    MissingNamedChannel { name: String },
    AmbiguousChannel { requested: String, candidates: Vec<String> },
    MissingFeature { feature: String },
    IncompatibleGroup { message: String },
    VersionChanged { expected: DatasetVersion, current: DatasetVersion },
    AccessDenied,
    OutputUnavailable { message: String },
}
```

Requirements are declarative where possible. A definition may add a typed group validator for
cross-input facts, such as “all inputs contain a channel named DAPI” or “all registration images
have compatible physical units.” `ResolvedDatasetBindings` records the exact channel IDs, label
IDs, axes, and units chosen by validation. Execution consumes these bindings instead of repeating
fuzzy name lookup.

There is one compatibility service:

```rust
trait JobDefinition: Send + Sync + 'static {
    type Payload: Serialize + DeserializeOwned + JsonSchema;
    const ID: JobDefinitionId;
    const VERSION: u32;

    fn input_contract(&self) -> JobInputContract;
    fn output_contract(&self) -> JobOutputContract;
    fn validate_group(
        &self,
        context: &CompatibilityContext,
        inputs: &[ResolvedDatasetInput],
        payload: &mut Self::Payload,
    ) -> Result<ResolvedJobPlan, Vec<CompatibilityIssue>>;
    fn run(&self, context: JobContext, payload: Self::Payload) -> JobResult;
}
```

The picker preview, launch draft, submission endpoint, retry, and worker preflight all call the
same erased registry entry. The registry binds the ID, schema, validator, resources, runner, output
contract, and cleanup behavior. It replaces definition-ID `match` blocks. JSON exists only at the
wire/persistence boundary and is decoded once into the definition's strict type.

### Output contracts

```rust
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobOutputContract {
    pub topology: OutputTopology,
    pub publication: PublicationMode,
    pub allowed_conflicts: BTreeSet<OutputConflictPolicy>,
    pub default_conflict: OutputConflictPolicy,
    pub cleanup: CleanupContract,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum OutputTopology {
    None,
    DerivedOverlayPerInput { suggested_suffix: String },
    MutateInput { namespaces: Vec<String> },
    SeparateDatasetPerInput { suggested_suffix: String },
    AggregateDataset,
    Collection,
    ArtifactBundle,
    CoupledOutputsPerInput { suggested_suffix: String },
}
```

The definition, not the form, determines legal topology. A request selects only permitted location,
name, and conflict policy. `MutateInput` requires an explicitly writable source and should be
uncommon: multi-group Zarr mutation is not atomically publishable and concurrent readers may see a
partial result. Independent scientific results default to an overlay.

## Cardinality table for ROZT jobs

| Workflow | Input contract | Queue shape | Output topology |
|---|---|---|---|
| Bead-to-epithelium | datasets, `MapEach(1..N)` | batch + N children | derived overlay per input |
| Cellpose/StarDist/SAM whole-image | datasets, `MapEach(1..N)` | batch + N children | derived overlay per input (or reviewed label publication) |
| Measurement from an existing label | datasets, `MapEach(1..N)` | batch + N children | derived overlay per input |
| Register and merge | ordered datasets, `Reduce(2..N)` | one job | aggregate dataset |
| Build analysis collection/reduction | homogeneous datasets, `Reduce(1..N)` | one job | collection/artifact bundle |
| Joint model fit with per-image products | `CoupledMap(2..N)`, only if required | one job | coupled outputs per input, atomic set |
| Convert uploaded images | uploads | batch + one child per file/series plan | separate dataset per child |
| Model/catalog maintenance | none | one job | none or artifact bundle |

Jobs with `None` are available from the Jobs page's New job menu but omitted from “Run job…” in the
file browser. Upload jobs are launched by the Upload action and omitted from a selected-dataset
action. A definition may choose not to advertise itself in the catalog even if it technically has
dataset inputs.

## File-browser to Jobs-page flow

### Catalog action

When one or more image datasets are checked, show one compact `Run job…` control beside other bulk
actions. Its menu is built from `GET /v1/job-definitions/compatible` for the complete selection:

- eligible definitions first;
- optionally, disabled definitions with a short reason;
- a `MapEach` label says, for example, “Bead-to-epithelium — 12 jobs”;
- a reduction says “Register and merge — 12 inputs -> 1 result”;
- jobs with no dataset input and upload-only jobs are absent;
- overlays are not selectable as image inputs unless a definition explicitly permits overlay kind.

Choosing an action does not start work. It creates a launch draft and opens the Jobs page with the
definition, input roles, and inputs preselected. The user can inspect/reorder inputs, choose output
names/location, and fill parameters before submission.

### Durable launch draft

Do not encode selected IDs in query parameters or transient global UI signals. Use:

```http
POST /v1/job-launch-drafts
Content-Type: application/json

{
  "definitionId": "analysis.bead-layer-distance",
  "definitionVersion": 2,
  "inputs": { "kind": "datasets", "datasets": [...] },
  "source": { "kind": "catalogSelection" }
}

201 { "id": "jd_...", "revision": 1, "expiresAtMs": ..., "url": "/?page=jobs&launch=jd_..." }
```

Drafts live in the job SQLite/state store, scoped to the authenticated principal and browser session
when available. Store the strict payload, expected dataset versions, resolved compatibility
snapshot, definition version, draft revision, creation/expiry, and last editor. An opaque random ID
is the only URL data. Default TTL can be seven days; successful submission records `submittedBatch`
but retains the read-only draft long enough that refresh/back restores the form. Editing uses
optimistic concurrency (`If-Match` or `expectedRevision`) so two tabs do not overwrite each other.

```http
GET    /v1/job-launch-drafts/{id}
PATCH  /v1/job-launch-drafts/{id}   # expected revision
DELETE /v1/job-launch-drafts/{id}
```

On refresh the Jobs page fetches the draft. Without `launch`, local unsaved form state may use
session storage as a convenience, but session storage is not the cross-page contract. Expired,
foreign, or deleted drafts show a clear message and an empty form; they never fall back to another
user's or another tab's selection.

### Jobs-page form

The selected definition owns the form schema and explanatory groups. The shared shell renders:

- input summary, role/order editor, and per-input compatibility;
- definition-specific parameters;
- an output section derived from `JobOutputContract`;
- resource choices allowed by the fixed server profile; and
- an exact launch summary (“12 independent jobs”, “12 inputs into one output”).

Validation is progressive but deterministic. Client checks improve feedback; the server is
authoritative. Changing definition, inputs, relevant payload fields, output location, or dataset
metadata invalidates the compatibility generation. Stale responses are ignored. Submit remains
disabled while validation is pending or has errors.

## Submission and batch API

Replace the singular submission at a versioned endpoint while retaining a migration adapter:

```rust
pub struct JobBatchSubmission {
    pub definition_id: JobDefinitionId,
    pub definition_version: u32,
    pub launch_draft_id: Option<JobLaunchDraftId>,
    pub launch_draft_revision: Option<u64>,
    pub inputs: JobInputSelection,
    pub payload: serde_json::Value,
    pub output: RequestedOutputPlacement,
    pub resources: RequestedResources,
}

#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum JobInputSelection {
    None,
    Datasets { datasets: Vec<DatasetInputRef> },
    Uploads { uploads: Vec<UploadInputRef> },
}
```

```http
POST /v2/job-batches
POST /v2/job-definitions/{id}/compatibility
GET  /v2/job-definitions
GET  /v2/job-batches/{batchId}
POST /v2/job-batches/{batchId}/cancel
POST /v2/jobs/{jobId}/cancel
```

Submission is atomic at **acceptance**:

1. open one database transaction;
2. resolve and authorize every logical input;
3. check expected versions, cardinality, roles, payload, compatibility, and output claims;
4. expand `MapEach` into N child manifests and reserve every output name;
5. persist the batch and all child manifests/ownership claims; then
6. commit and enqueue children.

If any input fails preflight, no child is accepted. After acceptance, children execute
independently. A failed child does not roll back successful siblings. The batch shows aggregate
counts and supports “cancel queued/running children” and “retry failed children.” Retry makes new
child jobs pinned to the versions chosen at retry; it never edits history.

For `Reduce` there is one child. For `CoupledMap`, there is one child and publication of its output
set is all-or-none. The API response explicitly states expansion:

```json
{
  "batchId": "batch-...",
  "mode": "mapEach",
  "jobs": [{"jobId":"...","inputDatasetId":"..."}]
}
```

## Derived overlays and bead-to-epithelium

### Physical layout

Bead definition version 2 writes a compact overlay group, for example:

```text
derived/
  <source-name>.bead-layer-distance.ome.zarr.partial.<job-id>/
    zarr.json                         # group; not visible until publication
    .rozt-job-owner.json
    labels/bjorn-layers/...
    labels/bjorn-surfaces/...
    labels/bjorn-beads/...
    labels/bjorn-large-af488/...
    tables/bjorn-beads/...
    tables/bjorn-large-af488/...
    reports/bead-layer-distance/<generation>/...
    provenance/job.json
```

The published root's group attributes include the existing required declaration:

```json
{
  "overlay": {"version": 1, "source": "../../source.ome.zarr"},
  "rozt": {
    "derivedOutput": {
      "version": 1,
      "baseDatasetId": "...",
      "baseDatasetVersion": 42,
      "definitionId": "analysis.bead-layer-distance",
      "definitionVersion": 2,
      "jobId": "...",
      "generationId": "...",
      "state": "complete"
    }
  }
}
```

Use a relative `overlay.source` when source and overlay share a tree. If a configured derived root
requires an absolute source, the server may write it only after resolving both through authorized
roots; clients never supply it. A future logical-source overlay format can remove this path coupling,
but version 2 should reuse current discovery and feature-root behavior.

The final directory name follows output placement and conflict policy. `Fail` is the safe default.
`Replace` publishes a new generation through backup + rename and retires the backup only after the
catalog sees the new result. A versioned-name policy is preferable for reviewed results, because an
analysis rerun must not silently destroy manual review.

### Adapter change

Change the bead adapter context from one writable copied dataset:

```rust
pub struct Context<'a> {
    pub input_dataset: &'a Path,      // read-only source image
    pub staging_overlay: &'a Path,    // job-owned output
    pub resolved_channels: &'a ResolvedBeadChannels,
    // progress, cancellation, artifacts...
}
```

The executable accepts distinct source and output locations, for example
`--zarr <input> --output-root <staging-overlay> --report-root <...>`. All writes are rooted at the
staging overlay; open the input read-only. Remove `prepare_bead_copy` and do not call
`clone_dataset_for_output`. Resolve C-Blue/AF488/AF594 through compatibility, preferably by channel
name/metadata rather than hard-coded indices. The adapter verifies that declared labels, tables,
reports, provenance, and overlay metadata exist before requesting publication.

### Why not add groups directly to the source?

An in-source label is convenient but gives poor isolation: a cancelled job can leave groups behind,
several jobs can collide, publication of multiple groups is not atomic, a read-only/S3 source cannot
be changed, and deleting a job becomes dangerously entangled with image ownership. The overlay
keeps intensity chunks single-copy while retaining ROZT's existing presentation of derived features
as belonging to their source image.

## Ownership, publication, cancellation, and clearing

Replace definition-specific cleanup guesses with persisted typed claims:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputClaim {
    pub claim_id: OutputClaimId,
    pub job_id: JobId,
    pub logical_output: LogicalOutputId,
    pub configured_root_id: OutputRootId,
    pub staging_relative_path: ValidatedRelativePath,
    pub destination_relative_path: ValidatedRelativePath,
    pub expected_owner_token: SecretOwnerToken,
    pub state: OutputClaimState,
    pub cleanup: CleanupPolicy,
}

pub enum OutputClaimState {
    Reserved,
    Staging,
    Validated,
    Publishing,
    Published { dataset_id: DatasetId, version: DatasetVersion },
    Cleaning,
    Cleaned,
    CleanupFailed,
}
```

Rules:

- The server constructs and canonicalizes paths under a configured root. The request contains only
  a root ID and validated relative name.
- The staging directory and owner file are created exclusively. Cleanup checks the token, job ID,
  root boundary, symlink policy, and claim state before removal.
- Jobs write only staging and job scratch. They cannot choose arbitrary output paths.
- Validate output structure, provenance, and source/version linkage before publication.
- Publish with an atomic rename on the same filesystem. Cross-filesystem copy is not atomic and is
  rejected as a publication plan; stage inside the destination parent/root.
- During `Publishing`, cancellation is deferred through the short commit section. Before it,
  cancellation removes staging. After `Published`, cancellation cannot delete the result.
- Clearing a job removes logs, transient previews, scratch, and history according to retention; it
  never removes a published output. Output deletion is a separate authorized catalog operation with
  dependency and ownership checks.
- A batch owns child references, not child outputs. Cancelling a batch requests cancellation of
  nonterminal children.
- On restart, recovery reconciles each claim: owned staging can resume or clean; a destination with
  the expected generation becomes `Published`; ambiguous states require operator review and are not
  deleted automatically.

Catalog publication should be event-driven: after rename, register/invalidate the destination and
increment the catalog revision immediately. A full filesystem rescan is a recovery mechanism, not
the normal way for a successful job to become visible.

## Security and concurrency

- Draft and submit endpoints require the same principal/session and CSRF protections as other
  mutations. Guest may be permitted by deployment policy, but ownership/audit identity is still
  recorded.
- Compatibility filters only datasets the principal may read and output roots it may use. It does
  not disclose hidden dataset IDs in rejection details.
- Dataset IDs, upload IDs, output-root IDs, and relative names cross the wire; absolute paths do not.
- Reject `..`, absolute components, platform prefixes, NULs, and symlink escapes. Apply the global
  symlink policy consistently at resolution, staging, validation, publication, and cleanup.
- Pin definition version, payload schema/version, input versions, resolved channel/feature bindings,
  model/artifact revisions, and output claim IDs in each child manifest.
- Revalidate access, input version, definition availability, and claim ownership immediately before
  execution and publication. A mismatch fails with a typed reason rather than silently rebinding.
- Output-name reservation is transactional. Concurrent submissions cannot both own `Replace` or
  `Fail` destinations.
- Audit launch-draft creation/update, batch submission, child expansion, cancellation, retry,
  publication, cleanup failure, and explicit published-output deletion.

## Manifest and database migration

Introduce manifest schema version 2 without rewriting historical files:

```rust
pub struct JobManifestV2 {
    pub schema_version: ManifestV2,
    pub id: JobId,
    pub batch_id: JobBatchId,
    pub definition: PinnedJobDefinition,
    pub inputs: Vec<DatasetInputRef>,
    pub resolved_inputs: ResolvedJobInputs,
    pub payload: serde_json::Value,
    pub output_claims: Vec<OutputClaimId>,
    pub resources: JobResources,
    pub submitter: PrincipalId,
    pub retry_of: Option<JobId>,
    // pinned implementation/model artifacts and timestamps
}
```

The reader remains an enum `JobManifestDocument::{V1,V2}`. V1 adapts to a legacy view with one
`source` role and its current `JobOutputTarget`; never fabricate additional inputs from mutable
runtime state. Summaries expose `input_count`, compact input names, `batch_id`, and typed published
outputs while retaining `input_dataset` only in the V1 compatibility response.

Migration order:

1. Add protocol types, registry contracts, compatibility endpoint, draft/batch/claim tables, and V2
   manifest reader/writer. Keep V1 submission routed through an adapter.
2. Convert one simple single-input job to the typed registry and prove UI/worker/retry/cleanup use
   the same entry.
3. Add catalog bulk action and launch drafts; initially advertise only converted definitions.
4. Convert registration/collection to ordered `Reduce`, removing `additional_input_roots` from new
   manifests.
5. Release bead definition version 2 and the separate source/output adapter. Version 1 remains
   readable and retry offers migration to v2 rather than rerunning the copying implementation.
6. Convert remaining independent image jobs to `MapEach`; then retire the V1 submission endpoint
   after stored manifests and clients no longer require it.
7. Replace `OwnedArtifact` definition-specific variants with output claims. Retain a V1 cleanup
   adapter only for old unfinished jobs.

### Existing copied bead results

Do not delete or rewrite them automatically. They are valid historical output datasets even though
they duplicate pixels. Provide an explicit migration command/job that:

1. identifies a v1 bead output and its source from its job manifest/owner metadata;
2. verifies image metadata and every copied pixel chunk against the source (metadata equality alone
   is insufficient before deleting data);
3. copies only `labels/bjorn-*`, `tables/bjorn-*`, `bjorn-report`, and provenance into a staged v2
   overlay;
4. validates and atomically publishes the overlay;
5. records the replacement relationship; and
6. leaves the copied dataset intact until the user separately confirms removal.

If source identity cannot be proven, report it and keep the old result. New bead runs use v2 and
never make the copy.

## UI details and failure behavior

- The browser selection remains selected when navigating back from Jobs.
- The Jobs form displays paths/names for people, but stores dataset IDs and versions.
- Ineligible inputs remain visible in the draft with row-level reasons; they are not silently
  dropped. The user can remove/replace them.
- `MapEach` output naming previews every destination and flags collisions before submit. A suffix
  template is expanded server-side from sanitized catalog names.
- Registration shows fixed/moving roles and drag ordering. Common named channels are a server
  computed dropdown; submission refuses a channel missing from any input.
- A batch row expands into children. Progress is aggregate and does not pretend partial success is
  one successful job.
- Cancel is available for accepted/starting/running children and active batches. Retry/clear are not
  shown for running jobs. Successful jobs have no cancel button.
- “Clear completed” updates the client optimistically after one batch API response; server cleanup
  is bounded/background and never includes published outputs.
- If a dataset changes between draft and submit, show `VersionChanged` and offer “revalidate with
  current version”; do not silently update the pin.
- A draft created for a definition version no longer installed opens read-only with a clear reason.

## Verification plan

Keep most coverage at protocol, registry, store, and HTTP levels; only a small browser test is
needed for wiring.

### Contract and serialization

- Round-trip every new protocol enum with camelCase golden JSON; reject unknown fields and wrong
  casing (including a regression test for `toggledOnly`-style drift).
- A typed client constructor cannot pair a definition ID with another definition's payload.
- V1 and V2 manifest fixtures load; writing always produces V2.
- Cardinality boundaries, role duplication, and ordinal gaps are rejected.

### Compatibility

- Table-driven axes/channel/feature requirements return stable issue codes and resolved bindings.
- Group validation detects a missing common registration channel before submit.
- Picker preview and final submit invoke the same registry validator and yield equivalent issues.
- Unauthorized/overlay-only datasets are absent or rejected without information leakage.
- Version changes between preview, draft, submit, worker start, and publish fail at the appropriate
  boundary.

### Drafts and UI handoff

- Multiple selected catalog rows create one principal-scoped draft; refresh and a new Jobs tab
  reproduce inputs, roles, definition, and parameters.
- Foreign principal, expired ID, stale draft revision, and deleted draft fail closed.
- Zero-input/upload definitions do not appear in the catalog action.
- `MapEach` says N jobs; `Reduce` says N-to-1; submit uses the same inputs displayed.

### Batches and lifecycle

- A `MapEach` selection transaction creates N children or none; output collision in child N accepts
  no children.
- Runtime failure of one child leaves successful siblings published and batch state partial-failure.
- Batch cancel stops queued/running children and leaves already published siblings intact.
- Retry failed creates new jobs and preserves old manifests.
- Ordered reduction preserves fixed/moving roles across persistence and restart.
- A synthetic `CoupledMap` test proves all-or-none publication even if no first-release job uses it.

### Output safety and atomicity

- Readers cannot discover a staging overlay; after rename they discover the complete overlay once.
- Cancellation before publication removes only token-matching staging/scratch.
- Cancellation racing publication yields either no output or one complete output, never a partial
  catalog entry.
- Clear history cannot delete a published overlay.
- Malicious relative names, symlink swaps, wrong owner tokens, cross-root paths, and cross-filesystem
  publication are rejected.
- Restart recovery handles each output-claim state without deleting ambiguous directories.

### Bead regression

- Run v2 on a fixture and assert the source tree's file list, metadata, mtimes, and chunk digests are
  unchanged.
- Assert no image pyramid exists in the output overlay.
- Assert expected labels, tables, reports, provenance, base dataset/version, and overlay link exist.
- Open the overlay through normal catalog discovery and verify source pixels plus overlay features.
- Select several fixtures: one batch creates one independent overlay child per input.
- Cancel during computation and assert no published overlay and no abandoned staging directory.
- Migration fixture converts a v1 copied result only after pixel equivalence; a mismatch leaves the
  old copy untouched.

## Acceptance criteria

The design is implemented when:

1. selecting N catalog images can open a compatible job form with all N inputs preserved through a
   refresh;
2. one submission expands independent work into N observable/retriable children or creates one
   ordered N-input reduction according to the definition contract;
3. zero-input and upload jobs remain available without polluting the dataset action;
4. compatibility and output legality come from the typed registry at both preview and submit;
5. bead-to-epithelium publishes only a compact derived overlay and never copies or mutates source
   pixels;
6. cancellation cleans unpublished owned data while successful outputs survive cancellation,
   history clearing, and restart; and
7. old manifests and copied bead results remain readable, with migration explicit and recoverable.
