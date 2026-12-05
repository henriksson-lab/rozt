# Extensible segmentation models, correction, and training plan

Status: core implementation complete; phase 7 extensions remain optional

Date: 2026-10-06

Repositories in scope:

- ROZT (`newvolim`): user interface, access control, HTTP protocol, job submission, review, and
  visualization.
- Blockflow: model-neutral segmentation contracts, model adapters, training and evaluation jobs,
  model bundles, large-image execution, and publication.
- `sam2-rs`: a faithful native translation of upstream SAM2 inference.
- `micro-sam`: a research and regression reference for SAM1 microscopy behavior and checkpoint
  compatibility. Production ROZT and Blockflow code do not execute it.

This plan extends [docs/plans/SAM_SEGMENTATION_PLAN.md](SAM_SEGMENTATION_PLAN.md). That document remains the
source for SAM work areas, prompt storage, z propagation, and whole-image execution. This document
generalizes the model boundary, adds direct correction and multiple classes, and defines how new
model revisions are trained and stored.

## Implementation checkpoint (2026-10-06)

Implemented and inspectable:

- immutable model descriptors, native bundle validation, registry discovery, and work-area model
  revision selection;
- SAM2 proposal correction with persisted include/exclude edits, adjustable visible brush, and
  exact accepted corrected masks;
- user-named annotation classes with stable IDs, object-table `class_id`, frozen class-schema
  revisions in annotation snapshots, and complete named schemas embedded in trained models;
- content-addressed annotation snapshots containing accepted masks, original prompts, frozen image
  recipes, and a digest of the exact rendered RGB crop verified again by the training runner;
- native frozen-encoder SAM2 mask-decoder training, deterministic later-epoch prompt simulation,
  candidate-versus-parent Dice/IoU/boundary evaluation on the same frozen split, immutable bundle
  publication, cancellation cleanup, and selection of trained revisions without restarting the
  server;
- decoder-only child loading for inference and chained fine-tuning from an installed trained
  revision; and
- a versioned Blockflow compiled-worker contract with bounded relative artifacts, typed model
  operations, request IDs, cancellation and health messages, framed interactive transport, and
  JSON Schema generated from the same Rust types;
- explicit audited deployment-alias and archive operations whose mutable state is stored outside
  immutable bundles, plus an inspectable ROZT model panel showing aliases and parent comparison.
- CPU/CUDA-aware native training selected from the fixed job profile, with an explicit `sam-cuda`
  build capability and refusal instead of silent CPU fallback; frozen image embeddings are reused
  across parent evaluation, epochs, and candidate evaluation within a bounded job cache.
- deterministic held-out target, parent, and candidate mask previews stored as digest-verified
  immutable bundle artifacts and displayed beside the numeric comparison in ROZT.
- durable epoch checkpoints for native SAM2 training, including decoder tensors, named AdamW
  moments, optimizer step count, strict recipe identity, and compact epoch history. Failed jobs can
  resume through the ordinary retry action; cancellation removes checkpoint scratch and successful
  publication embeds `history.jsonl` in the immutable model bundle.
- native SAM1 ViT-B inference through Blockflow, including direct loading of original safetensors
  and micro-sam PyTorch checkpoints, cached embeddings, point/box/dense-mask prompts, capability
  filtered ROZT tools, and simultaneous registration with SAM2. The official `vit_b_lm` checkpoint
  was exercised natively on cells3d without a Python runtime.
- native SAM1 ViT-B decoder fine-tuning through the same immutable snapshots and job contract as
  SAM2. Image and prompt features are detached and reused, only `mask_decoder.*` variables are
  optimized, retry checkpoints retain weights plus AdamW moments, child revisions retain the full
  user-named class schema, and installed decoder overlays load through the SAM1 inference adapter.
  A native one-step cells3d probe against the official micro-sam `vit_b_lm` checkpoint produced a
  finite loss/Dice pair, saved the decoder safetensors, reloaded the overlay, and decoded a mask;
  no Python process participated.
- deterministic class-balanced native training epochs and a Jobs-page active-learning review
  queue derived from durable work areas. The queue ranks unaccepted proposals and accepted masks
  by recorded model uncertainty, manual correction effort, and underrepresented named classes,
  and opens the selected work area directly for review.
- simultaneous configuration of native SAM2.1 Hiera Tiny, Small, Base+, and Large revisions. The
  selected variant now follows its immutable descriptor into the worker, z propagation, native
  trainer, retry provenance, model artifact digest, and trained decoder overlay rather than being
  reconstructed as Hiera Tiny.
- a model-neutral `model.train-sam-decoder` wire definition. The earlier SAM2-specific definition
  remains readable and retryable for stored jobs, but new browser submissions use the generic
  contract shared by SAM1 and SAM2.

Still pending includes optional micro-sam automatic-instance decoder artifacts, optional
Blockflow-owned semantic heads, persistent embedding stores, and BioImage.IO exchange. The
implemented production path executes no Python.

## Decisions

1. **Keep `sam2-rs` a basic translation.** Missing upstream inference behavior belongs in
   `sam2-rs` and must be verified against the pinned Meta implementation. Microscopy heads,
   adapters, training policy, model catalogs, and experimental architecture changes belong in
   Blockflow.
2. **A model is selected by an immutable model-revision ID.** A browser never sends a checkpoint
   path or executable. Every preview, accepted result, training set, and job records the exact
   model revision and runtime revision.
3. **Inference and training are separate capabilities.** A model may support interactive prompts,
   automatic instance segmentation, semantic segmentation, z/video propagation, training, or a
   subset. The UI is generated from declared capabilities instead of a model-family switch.
4. **A corrected mask is authoritative annotation data.** The model proposal, manual corrections,
   and final composed mask remain distinguishable. Training uses accepted final masks, never an
   unreviewed proposal.
5. **Instance identity and semantic class are independent.** The integer in an instance label
   image identifies an object. A column in its object table identifies the object's semantic
   class. Users name every annotation class. SAM itself remains class agnostic.
6. **Mutually exclusive classes share a dense label image.** Structures that may overlap use
   separate segmentation layers. This is efficient for large cell sets and maps cleanly to
   OME-Zarr label images without silently flattening overlaps.
7. **Training is a normal cancellable Blockflow job.** It may run locally or through the planned
   SLURM backend, emits normal progress and logs, writes into staging, and publishes an immutable
   model revision only after validation succeeds.
8. **Production code does not execute Python.** Inference, preprocessing, training, evaluation,
   checkpoint conversion, and publication use native compiled implementations owned by Blockflow
   or a registered native worker. Python is permitted only as regression code that produces or
   checks reference fixtures; it is never a production runtime or job dependency.

## Goals

- Let a user choose a compatible installed model when starting or revisiting a work area.
- Support SAM2 variants, micro-sam/SAM1 microscopy checkpoints, Cellpose, StarDist, and later
  promptable or automatic models without adding model-specific logic to ROZT views.
- Complete missing `sam2-rs` inference operations while preserving translation fidelity.
- Turn accepted and corrected annotations into versioned training data.
- Fine-tune a model-specific head, adapter, decoder, or full model through a reproducible job.
- Store, compare, select, archive, and reuse trained model revisions.
- Provide an immediate brush and eraser editor with a visible cursor footprint and exact control
  over brush size.
- Support semantic classes and instance IDs without confusing the two or corrupting overlaps.
- Preserve all scientific provenance required to reproduce a result.

## Non-goals for the first implementation

- Running arbitrary commands supplied by a browser.
- Mutating an installed checkpoint in place.
- Training synchronously during a brush stroke or immediately after every accepted object.
- Claiming that head-only training means the same network components for every model family.
- Encoding overlapping biological structures into one dense integer plane with an undocumented
  priority rule.
- Adding training policy or experimental trainable components to `sam2-rs`; native training
  belongs in Blockflow even when it reuses faithfully translated SAM2 operations.
- Executing Python for production inference, training, conversion, or data preparation.

## Research findings that shape the design

### Promptable models return masks, not semantic classes

Original SAM and SAM2 produce object masks from prompts. Their normal output does not identify the
biological class of an object. Automatic mask generation similarly emits masks, boxes, areas, and
quality scores. ROZT must therefore own the selected class and attach it when the object is
accepted.

micro-sam follows this model for interactive segmentation. Its microscopy checkpoints are
fine-tuned SAM1 checkpoints. Its training code samples individual instances from integer instance
label images and simulates iterative prompts. It can update the full model, freeze named
components, use parameter-efficient encoder adapters, and train an additional automatic-instance
decoder.

### Existing editors separate the active segment from paint behavior

napari has a selected integer label, brush-size control, background label zero, a label picker,
and a preserve-labels option. It binds `[` and `]` to brush-size changes and provides a shortcut for
a fresh object ID.

3D Slicer edits a selected segment and explicitly offers overwrite-all, overwrite-visible, and
allow-overlap behavior. Its editable segmentation representation can hold overlapping binary
segments; flattening those segments to one label map necessarily gives one segment priority.

ROZT should copy the explicitness of these controls, while retaining its efficient dense instance
images for the common non-overlapping case.

### Human correction and model improvement are separate transactions

MONAI Label treats annotation saving, training, scoring, and model inference as separate server
operations. Training can start from a pretrained checkpoint, publishes a best checkpoint, and
retains metrics and logs. This matches the existing ROZT job system better than online mutation of
a live model.

### Storage standards do not solve every application concern

OME-NGFF label images are integer multiscale images and allow multiple named label images beneath
one source image. Color and per-value properties can be recorded. The specification does not give
one integer pixel more than one simultaneous value, so overlapping structures need multiple label
images or a separate binary-segment representation.

BioImage.IO is useful as an import/export format for supported models, weights, preprocessing, and
test tensors. A ROZT model bundle still needs additional prompt capabilities, label semantics,
runtime identity, training lineage, and large-image policy.

## Ownership boundaries

| Component | Responsibility |
| --- | --- |
| ROZT UI | Model picker, class picker, prompt tools, correction tools, brush cursor, local stroke rendering, training form, metrics comparison, deployment selection |
| `newvolim-protocol` | Shared model descriptors, capability enums, correction patches, class schemas, training requests and responses |
| ROZT server | Authentication, authorization, model catalog API, work-area pinning, job creation, registry indexing, serving artifacts and logs |
| Blockflow model API | Model-neutral inference sessions, input/output schemas, preprocessing, model adapters, timing, cancellation |
| Blockflow workflows | Annotation snapshots, training, evaluation, whole-image inference, deterministic merging, staging and publication |
| Blockflow model registry | Bundle validation, content digests, lineage, compatibility checks, atomic installation and aliases |
| `sam2-rs` | Pinned SAM2 model construction, checkpoint loading, preprocessing defined by upstream, image/video inference, and parity fixtures |
| Native trainer/runtime | An in-process Rust implementation or fixed preinstalled compiled worker invoked through a typed Blockflow contract |

ROZT must not import Candle or model-family crates. It consumes protocol types and calls Blockflow
through the server. Blockflow may offer in-process and compiled-worker adapters behind the same
capability contracts. Python interpreters, Python environments, and Python model servers are not
part of deployment.

## Model concepts

### Stable identifiers

- `model_family`: architecture and weight compatibility, for example `sam2.1-hiera`, `sam1-vit`,
  `cellpose`, or `stardist2d`.
- `model_id`: a human-meaningful lineage, for example `teresa-pbmc-sam2`.
- `revision_id`: immutable digest of the complete model bundle.
- `runtime_id`: exact adapter and implementation revision, for example
  `blockflow-sam2-rs-v1` or `blockflow-sam1-v1`.
- `deployment_id`: a mutable server-side alias such as `interactive-default`; it resolves to one
  revision before a session or job starts.

Work areas and jobs resolve aliases once and then retain the immutable `revision_id`. Changing a
server default cannot change an existing work area silently.

### Capability descriptor

Add shared Rust types in `newvolim-protocol` and a corresponding validated Blockflow type. At
minimum a model revision declares:

```text
task kinds
  interactive_binary_instance
  automatic_instance
  semantic_segmentation

prompt capabilities
  positive_points, negative_points, boxes, dense_mask, prior_logits

dimensionality
  2d, native_3d, ordered_sequence

training capabilities
  mask_decoder, semantic_head, instance_decoder, adapters, full_model

input schema
  channel count/rules, dtype, normalization, spatial units, crop constraints

output schema
  binary candidates, dense class logits, local instances, quality fields

execution constraints
  supported devices, estimated memory, batching, fixed input shape
```

The UI shows only operations supported by the selected revision. For example, selecting Cellpose
must not expose point prompts, and selecting a SAM model without temporal support must not expose z
propagation.

### Blockflow interfaces

Do not stretch the existing scalar-tile `SegmentBackend` to cover all promptable models. Retain it
for Cellpose/StarDist-style local instance models and add model-neutral contracts approximately
like:

```rust
trait InteractiveSegmentationModel {
    fn descriptor(&self) -> &ModelDescriptor;
    fn encode(&mut self, image: ModelInput) -> Result<EmbeddingHandle>;
    fn predict(
        &mut self,
        embedding: &EmbeddingHandle,
        prompts: &PromptSet,
        prior: Option<&MaskPrior>,
    ) -> Result<MaskCandidates>;
}

trait AutomaticSegmentationModel {
    fn descriptor(&self) -> &ModelDescriptor;
    fn infer_window(&mut self, image: ModelInput) -> Result<ModelOutput>;
}
```

The concrete API may use enums rather than trait objects where device ownership requires it. The
contract must keep tensors, HTTP types, and executable paths private to adapters. Inputs and
outputs use plain arrays, typed geometry, bounded RLE masks, and explicit coordinate transforms.

Training is expressed as a durable `TrainingRecipe` and job runner rather than a method on a
long-lived inference object. Each family-specific trainer validates which trainable scopes it
supports.

### In-process and compiled-worker runtimes

Support two adapter forms:

1. **Native Rust:** the Blockflow adapter owns a Rust model such as `sam2-rs`, `cellpose-rs`, or
   `stardist-rs`.
2. **Compiled worker:** Blockflow launches a server-configured native executable and exchanges a
   versioned request manifest plus binary array/mask artifacts in a job directory. The browser can
   select a registered runtime but cannot supply a command, environment variable, or path. A
   worker may be used to isolate devices or dependencies, but it must not invoke a Python
   interpreter internally.

The compiled-worker form provides:

- native SAM-family training without placing training policy in `sam2-rs`;
- process isolation for large native model runtimes;
- native SAM1-compatible microscopy inference and fine-tuning;
- future model families without changes to ROZT.

An interactive compiled runtime should be a supervised long-lived worker with framed typed
messages, request IDs, bounded inputs, cancellation, and health checks. Batch training and
whole-image inference can use the existing job-directory protocol.

Python may be used in an explicitly marked regression workflow to generate upstream reference
tensors or compare a native implementation with a pinned reference. Such fixtures are small,
versioned, and checked into an appropriate test-data location. Normal builds, application runs,
training jobs, and release validation do not require Python.

## Policy for `sam2-rs`

Create and maintain a conformance matrix against a pinned upstream Meta SAM2 commit. For every
operation needed by Blockflow, record:

- implemented or missing;
- supported variants and devices;
- checkpoint compatibility;
- reference fixture and numerical tolerance;
- known performance-only differences.

When an upstream operation is missing:

1. add a direct translation in `sam2-rs`;
2. add a small upstream-generated parity fixture;
3. verify all supported checkpoints whose tensor shapes are affected;
4. expose it through the existing predictor API;
5. wrap it in Blockflow.

Do not add microscopy normalization, label classes, trainable adapters, or a modified decoder to
`sam2-rs`. A Blockflow model may compose the translated SAM2 encoder with a Blockflow-owned head or
adapter. Its bundle records the base SAM2 revision and the additional weights separately.

If a required translation is incomplete, that capability remains unavailable in production until
the native implementation is complete. A pinned upstream Python implementation may be exercised
only by regression tooling to produce parity evidence. It is not a runtime fallback.

## micro-sam support

micro-sam can be represented as several model revisions rather than as a special UI mode:

- original SAM1 ViT-B/L/H or MobileSAM weights;
- a microscopy-fine-tuned SAM1 checkpoint such as `vit_b_lm`;
- optionally an attached micro-sam UNETR automatic-instance decoder;
- optionally PEFT adapter weights plus their immutable base checkpoint.

The first implementation adds a native SAM1-compatible inference adapter and checkpoint importer
under the Blockflow model boundary. A small faithful SAM1 translation crate is acceptable if it
keeps base architecture translation separate; microscopy adapters, heads, preprocessing, and
training still belong to Blockflow. Imported micro-sam checkpoints are copied into a validated
model bundle and addressed by digest. micro-sam itself is used only to generate regression
fixtures for the native implementation.

micro-sam training consumes instance masks rather than semantic class IDs for the promptable SAM
loss. The class column remains valuable for sampling, stratified evaluation, and training a
separate semantic head, but it must not be confused with an object ID.

## Model bundle and registry

### Bundle layout

Each immutable revision is a directory such as:

```text
models/<model-id>/<revision-id>/
  manifest.json
  weights/
    base.safetensors              # present for a self-contained model
    adapter.safetensors           # optional
    head.safetensors              # optional
  label-schema.json               # optional semantic classes
  preprocessing.json
  training/
    recipe.json
    annotation-snapshot.json
    metrics.json
    history.jsonl
  tests/
    inputs/
    expected.json
  provenance.json
```

Large immutable base weights may be held once in a content-addressed blob store and referenced by
digest. A portable export materializes all required blobs.

`manifest.json` includes:

- schema version, model family, model ID, revision ID, parent revision;
- capabilities and input/output schemas;
- runtime compatibility and minimum adapter version;
- every artifact's digest, size, media type, and role;
- preprocessing and postprocessing versions;
- license/source metadata for imported models;
- training and evaluation summary;
- creation time and actor;
- compatibility claims verified during installation.

Every model trained from typed annotations embeds the complete immutable label-schema snapshot,
including user-supplied class names, stable IDs, colors, hierarchy, and ontology terms. The model
manifest records whether those classes are model outputs, sampling metadata for a class-agnostic
prompt model, or targets for a separate classification head. A later rename creates a new schema
revision; it does not retroactively change what an existing model output means.

Use safetensors where the runtime supports it. Never deserialize an arbitrary executable object
from an uploaded checkpoint. Process-backed runtimes validate native checkpoints inside an
isolated staging job before publication.

### Registry storage

The bundle manifests and weight blobs are authoritative. SQLite indexes model IDs, revisions,
capabilities, aliases, ownership, and visibility for fast listing. It can be rebuilt from bundles.

Publication is transactional:

1. trainer writes a staging bundle;
2. validate schema, digests, expected tensor names/shapes, and required test prediction;
3. evaluate it;
4. atomically install the immutable revision;
5. insert the SQLite index row;
6. optionally move a deployment alias in a separate audited operation.

Cancellation removes the staging directory and leaves parent models and aliases untouched.

Initially every authenticated user may list and use installed shared models, matching the current
job policy. Record an owner on user-created revisions so private/shared policy can be added without
migrating the model format.

## ROZT model selection

Add a **Model** control to a segmentation work area's compact controls. It lists compatible
revisions grouped into:

- server defaults;
- pretrained models;
- models trained in this ROZT installation;
- archived revisions, hidden unless requested.

Each row shows name, family, revision abbreviation, applicable task, input channels, 2D/3D
support, and validation summary. A details action shows complete provenance and metrics.

Changing model on a work area:

- is an explicit operation;
- invalidates the embedding and current proposal;
- preserves user prompts and manual corrections after confirming their geometry remains valid;
- records the new immutable revision;
- never changes an already accepted object.

The catalog API returns typed descriptors. It does not reveal filesystem paths.

## Direct mask correction

The general pick-and-paint implementation and storage contract is recorded in
`docs/design/PICK_PAINT_SEGMENTATION_DESIGN.md`. Its Blockflow brush engine is shared by direct SAM correction,
dense label sidecars, and fragment relation editing.

### Four distinct mask states

For the active object, retain:

1. `proposal`: the binary mask produced by the selected model;
2. `force_include`: pixels the user explicitly added;
3. `force_exclude`: pixels the user explicitly removed;
4. `final`: `(proposal OR force_include) AND NOT force_exclude`.

The final mask updates locally as the pointer moves. No inference round trip is required to show a
brush correction.

Provide three correction tools with unambiguous names:

- **Add** paints `force_include` and clears `force_exclude` beneath the stroke.
- **Remove** paints `force_exclude` and clears `force_include` beneath the stroke.
- **Reset correction** clears both planes beneath the stroke, revealing the proposal again.

The existing prompt-mask add/subtract/erase concepts can use the same rasterizer but are different
data. Prompt painting influences the next model prediction. Correction painting modifies the final
mask directly. The UI must label these modes separately.

An explicit **Refine from corrected mask** action may send the composed final mask back to a model
that supports dense-mask prompts. Re-running Preview does not implicitly reinterpret or discard
manual corrections.

### Brush interaction

- Show the exact circular footprint below the pointer before pointer-down and during drawing.
- Render the footprint in the existing image overlay canvas so it follows transforms without DOM
  layout delay.
- Use an inner class/tool color and a contrasting outer hairline so it remains visible over bright
  and dark pixels.
- The user-facing control is **diameter**, not radius. Provide a compact slider and numeric field.
- Default units are screen pixels, giving predictable hand movement at every zoom. Convert the
  radius to level-zero coordinates for every recorded point. Optionally allow image pixels or
  physical units for reproducible morphological editing.
- `[` and `]` shrink/grow the diameter. `Shift` plus wheel may do the same when it does not conflict
  with slice navigation. The ribbon control and cursor update immediately.
- Interpolate between pointer samples so fast movement cannot leave holes.
- One drag is one undo step. Pointer pressure is ignored initially.
- Brush drag remains a drawing gesture; the general drag-to-pan behavior does not apply to an
  active brush or eraser.

The current `sam_brush_radius` should become a typed brush setting. Migrate the UI from the current
numeric radius field to the diameter control while preserving existing saved stroke geometry.

### Correction storage

Use sparse 256 by 256 level-zero tiles with include and exclude bit planes, matching the existing
tri-state prompt-mask representation. Store proposal identity and correction revision separately.
Dirty tiles are rasterized locally and uploaded after a stroke, not on every pointer event.

For each accepted object, provenance records:

- model proposal ID and model revision;
- prompt revision;
- correction revision;
- counts of added and removed pixels/voxels;
- final-mask digest;
- actor and timestamp.

Training snapshots read the accepted final mask. They may also retain proposal/correction pairs to
measure correction effort and later train interactive correction behavior.

## Multiple labels and objects

### Terminology

- **Background:** pixel value zero.
- **Instance ID:** stable nonzero `u64` identifying one object in a segmentation result.
- **Class ID:** stable small integer defined by a versioned label schema, for example nucleus,
  lymphocyte, or artifact.
- **Segmentation layer/result:** one spatial label image plus its object table and class schema.
- **Active class:** class assigned to a new object.
- **Active object:** existing instance receiving prompts or corrections.

Never use the display color as class identity. Names and colors may change; IDs remain stable.

### Label schema

A versioned schema contains:

```text
schema_id, revision
classes[] {
  class_id: u32,
  name,
  color_rgba,
  optional parent_class_id,
  optional description/ontology term,
  optional hotkey,
  enabled
}
```

Removing a class disables it for new annotations but does not invalidate existing objects. Renaming
or recoloring creates a new schema revision while retaining `class_id`.

Creating an annotation class always asks the user for its name. Generated placeholders such as
`class 1` may be offered as editable defaults but may not be the only stored identity. Class names
must be unique within one schema revision after trimming and case folding. The UI shows names in
the class picker, object inspector, filters, training form, metrics, and model picker.

Every annotation type is therefore a `(class_id, user-supplied name)` entry, including binary-looking
workflows with only one foreground type. An immutable training snapshot freezes the complete named
schema and repeats the matching name on each sample as an integrity check. Every retrained model
revision embeds that same schema; publishing a trained revision without it, or with unnamed types,
is invalid. A later rename creates a new schema revision and does not rewrite an existing model.

For instance segmentation, label pixels store `instance_id`; the object table stores `class_id`.
The renderer joins the spatially selected object rows to class colors. It may also offer the
existing hashed instance coloring.

For true semantic segmentation with no object identity, pixels may store `class_id` directly and
the result declares `semantic_segmentation`. The two storage meanings must never share an
unmarked array.

### Editing and overlap policy

For a dense instance result, expose:

- **Overwrite existing**: added pixels move to the active object and are removed from other
  instances. This is the default for mutually exclusive cell instances.
- **Preserve existing**: paint affects only background and the active object.

Do not offer **Allow overlap** for a single dense label image because one integer pixel cannot hold
two object IDs. If structures may overlap, create or select separate segmentation layers, for
example nuclei and cytoplasm. ROZT can show and edit those layers together.

A later binary-segment store could support arbitrary overlapping segments as an editable canonical
representation and materialize prioritized OME-Zarr views. It is unnecessary for the initial
cell-instance workflow and should not be smuggled into the dense format.

### UI workflow

1. Select a target segmentation layer.
2. Select the active class from named colored chips or keyboard shortcuts.
3. Choose **New object** or pick an existing object under the pointer.
4. Generate a proposal, or draw without a model.
5. Correct it with Add/Remove/Reset.
6. Accept the final mask with an explicit conflict policy.

Picking an existing object sets both its instance and class. Changing its class is a separate
audited table edit and does not rewrite mask pixels.

## Annotation snapshots for training

Training must never read a moving set of live labels. A **training snapshot** is an immutable
manifest containing:

- source dataset IDs and array revisions;
- source channel recipes and normalization;
- selected segmentation result revisions;
- exact accepted object IDs, classes, and final-mask digests;
- inclusion/exclusion filters and review-state requirements;
- crop and context policy;
- train/validation/test assignment;
- random seed and sampling policy;
- snapshot creator and time.

The snapshot also contains the full label-schema revision and class-name snapshot. The child model
bundle copies this snapshot rather than merely referring to mutable dataset metadata.

Default inclusion requires an accepted/reviewed final mask. Draft proposals and deleted objects
are excluded. A user can deliberately include imported ground truth.

Split by source image, acquisition, or specimen when that grouping exists; do not randomly split
neighboring crops from the same image across training and validation. Show counts by image, object,
and class before the job starts.

Materialize only the compact manifest initially. Workers read source chunks and masks through
Blockflow's shared cache. A portable export may package the referenced crops and masks.

## Training recipes

The user chooses:

- base model revision;
- annotation snapshot;
- supported trainable scope;
- training profile and maximum memory/device profile;
- optional class subset and balancing;
- output model name.

Model-specific trainable scopes are declared capabilities:

- `mask_decoder`: SAM prompt/mask decoder while encoders are frozen;
- `semantic_head`: Blockflow-owned class head on frozen or adapted embeddings;
- `instance_decoder`: micro-sam-style automatic instance decoder;
- `adapter`: LoRA or another declared parameter-efficient adapter;
- `full_model`: full fine-tuning.

ROZT may call these “head”, “adapter”, and “full model,” but the manifest records exact parameter
names and counts. Unsupported combinations are rejected before job submission.

### SAM training data

For promptable SAM-family training, convert each accepted instance into binary object targets and
simulate boxes, positive points, negative points, and iterative correction points. Generate later
points from false-negative and false-positive regions, following the principle used by micro-sam
and upstream SAM2 training. Preserve the simulation parameters in the recipe.

Semantic classes can guide balanced sampling and per-class metrics. A standard SAM mask decoder is
still trained to segment the prompted object, not to emit that class. Classification requires a
separate declared head or a downstream object classifier.

### Initial trainer choices

1. **SAM2:** a Blockflow-owned native trainer that composes faithfully translated SAM2 operations
   with a trainable mask decoder or adapter. Start with a conservative frozen-encoder recipe and
   publish checkpoints that `sam2-rs` can load for inference.
2. **SAM1/micro-sam-compatible:** a native trainer supporting decoder-only, parameter-efficient,
   or full fine-tuning and an optional automatic-instance decoder. Match micro-sam behavior with
   regression fixtures rather than invoking micro-sam during a job.
3. **Blockflow-owned heads:** use a native Rust tensor framework with reliable gradients,
   optimizer state, mixed precision where supported, and safetensors export. This remains
   independent of `sam2-rs` training policy.

Training output is converted into the bundle's safe immutable representation. For a SAM2 child,
validate tensor names and shapes and load it through `sam2-rs` before publication.

## Evaluation and promotion

Every training job evaluates the candidate and its parent on the same held-out snapshot. At
minimum record:

- object Dice and IoU;
- boundary F score at a declared tolerance;
- false split and merge counts for automatic instance output;
- per-class results where classes exist;
- interactive quality after 1 point, box, and a fixed sequence of corrective points;
- median encoder, decoder, and end-to-end latency;
- peak host and device memory;
- number of annotations and images represented.

A successful job installs the candidate revision but does not silently make it the default. The
user can compare it with its parent and explicitly select it for a work area. Moving a shared
deployment alias is a separate audited action.

The model list shows metrics together with dataset/snapshot identity. A metric from another image
domain must not appear as a direct unlabeled comparison.

## APIs and wire contracts

Add shared protocol routes approximately as follows:

```text
GET    /v1/models
GET    /v1/models/{modelId}/revisions/{revisionId}
POST   /v1/models/import
POST   /v1/models/{modelId}/archive
GET    /v1/label-schemas
POST   /v1/label-schemas

POST   /v1/datasets/{dataset}/annotation-snapshots
GET    /v1/annotation-snapshots/{id}
POST   /v1/jobs/train-model

PATCH  /v1/datasets/{dataset}/sam/work-areas/{id}/corrections
```

Existing work-area and preview messages gain `model_revision_id`; accepted objects gain
`class_id`, `correction_revision`, and `final_mask_digest`. Use shared Rust structs with
`#[serde(rename_all = "camelCase", deny_unknown_fields)]` and tagged enums. Generate any
process-runner JSON schema from the same Rust contract instead of maintaining a second handwritten
field mapping.

Large correction patches remain binary framed messages with typed metadata. Model manifests and
job recipes are JSON because they are small, inspectable, and versioned.

## Security and resource controls

- Clients select registered IDs only; server configuration owns executable and filesystem paths.
- Import copies or content-addresses artifacts beneath the model store after size, digest, format,
  and license/source metadata validation.
- Training jobs obey the existing fixed server profiles and declared maximum memory.
- Local and SLURM runners receive the same immutable input manifest.
- Do not expose trainer environment variables or arbitrary command arguments in the web form.
- A model worker is restarted after failure and cannot publish partial weights.
- Cancelling a job removes its staging artifacts. Retained logs record why it ended.

## Implementation phases

### Phase 0: translation and current-code audit

- Write the `sam2-rs` conformance matrix and identify operations used by Blockflow that lack parity.
- Complete missing translations in `sam2-rs`; keep architecture changes out.
- Inventory current hard-coded Hiera Tiny choices, checkpoint paths, and SAM-specific protocol
  fields.
- Record the current prompt brush behavior and migrate it without losing saved work areas.

Exit criterion: every SAM2 operation the current viewer uses has an upstream parity fixture, and
the remaining extension points are named.

### Phase 1: model catalog and selection

- Add Blockflow `ModelDescriptor`, capability enums, immutable bundle validation, and registry.
- Add native SAM2 adapters for all translated variants that are actually installed.
- Generalize the ROZT worker from hard-coded `Sam2Variant::HieraTiny` to a selected immutable
  model revision.
- Add catalog APIs and a capability-filtered model picker.
- Pin work areas, previews, accepted results, and whole-image jobs to revision and runtime digests.

Exit criterion: two installed SAM2 variants can be selected in one server session and provenance
shows which produced each result.

### Phase 2: final-mask correction editor

- Split prompt-mask state from final correction state.
- Add proposal/include/exclude/final composition in the UI.
- Add Add, Remove, and Reset correction tools.
- Replace radius-only input with diameter slider, numeric entry, shortcuts, and cursor footprint.
- Persist sparse correction tiles and make one stroke one undo action.
- Commit the composed final mask and retain correction provenance.

Exit criterion: a user can generate a wrong proposal, repair its boundary without another model
call, reload the page, and commit exactly the visible mask.

### Phase 3: semantic classes

- Add versioned label schemas and named class controls.
- Add `class_id` to instance object tables and accepted-object requests.
- Support class colors, class filtering, class reassignment, and per-class counts.
- Implement Overwrite existing and Preserve existing policies.
- Guide overlapping structures into separate segmentation layers.

Exit criterion: one result contains multiple named object classes while retaining distinct stable
instance IDs, and two overlapping structure layers remain lossless.

### Phase 4: native model families and compiled workers

- Add the versioned native compiled-worker protocol in Blockflow.
- Implement native SAM1-compatible inference and checkpoint loading behind Blockflow.
- Register micro-sam pretrained and microscopy-fine-tuned SAM1 checkpoint revisions without
  executing micro-sam.
- Support optional micro-sam automatic-instance decoder artifacts.
- Compare native implementations with checked-in reference fixtures using the same input recipe
  and prompts. Python is allowed only in the separate fixture-generation/regression workflow.

Exit criterion: model selection can switch between native SAM2 and at least one micro-sam model
without model-specific UI or HTTP types.

### Phase 5: snapshots and training jobs

- Create immutable annotation snapshots from accepted final masks.
- Add the training recipe and capability validation.
- Implement native SAM2 and SAM1-compatible trainers as fixed Blockflow job definitions.
- Stream progress, logs, metrics, and resource use into the Jobs view.
- Validate and atomically install successful child revisions; clean staging on cancellation.

Exit criterion: corrected ROZT annotations can produce a child model revision that survives a
restart, is selectable, and records its exact parent and training snapshot.

### Phase 6: evaluation and deployment workflow

- Add parent/candidate metric comparison and qualitative held-out previews.
- Add explicit archive and deployment-alias operations.
- Add class-balanced sampling and active-learning queues based on uncertainty or correction effort.
- Make local and SLURM training use the same recipe and bundle publication steps.

Exit criterion: users can iteratively annotate, train, compare, and choose a revision without an
implicit model replacement.

### Phase 7: optional Blockflow model extensions

- Add Blockflow-owned semantic or instance heads when their benefit is demonstrated.
- Add persistent embedding stores keyed by model and preprocessing revision.
- Add BioImage.IO import/export for compatible bundles.
- Consider an overlapping binary-segment store only if real workflows require overlap within one
  logical segmentation layer.

## Focused verification

Avoid a broad test campaign before the workflow is visible. Each phase needs a small number of
contract tests:

- model alias resolves once and an existing work area remains pinned after alias change;
- incompatible capabilities are rejected before inference;
- native SAM2 translated operations match pinned upstream fixtures;
- final-mask composition obeys `(proposal OR include) AND NOT exclude`;
- cursor footprint and committed raster use the same coordinate/radius conversion at two zooms;
- instance IDs and class IDs survive round trip without being interchanged;
- preserve and overwrite policies change only the expected object pixels;
- a training snapshot stays unchanged after live annotations change;
- cancelled training leaves no published revision;
- a published child bundle loads and runs through its declared inference runtime.

Use a small microscopy fixture with at least two touching classes, one deliberately poor proposal,
and an overlap represented in a second layer. Perform broader performance and model-quality
evaluation after these workflows are inspectable in the UI.

## Open implementation choices to settle with measurements

- Which SAM2 trainable scope gives useful improvement for the available amount of annotation:
  decoder, adapter, or full fine-tuning.
- Whether SAM2 child checkpoints should be self-contained or use a Blockflow-owned delta format
  referencing an immutable base revision.
- Which Rust tensor and optimizer path provides reliable native training, checkpoint resume, and
  acceptable device performance.
- When persistent embeddings save enough time and disk IO to justify their invalidation and
  storage complexity.
- Whether real datasets require overlapping same-layer instances. Until demonstrated, separate
  layers are the supported lossless representation.

## Sources

- Local micro-sam assessment:
  `/home/mahogny/github/em/found/micro-sam-rs/design_microsam.md`
- [micro-sam documentation and fine-tuning workflow](https://computational-cell-analytics.github.io/micro-sam/)
- [Meta SAM2 repository](https://github.com/facebookresearch/sam2)
- [Meta SAM2 training documentation](https://github.com/facebookresearch/sam2/blob/main/training/README.md)
- [Meta original SAM repository](https://github.com/facebookresearch/segment-anything)
- [napari Labels editing documentation](https://napari.org/dev/howtos/layers/labels.html)
- [3D Slicer Segment Editor](https://slicer.readthedocs.io/en/5.8/user_guide/modules/segmenteditor.html)
- [MONAI Label documentation](https://docs.monai.io/projects/label/en/latest/index.html)
- [OME-NGFF 0.6 label-image specification](https://ngff.openmicroscopy.org/specifications/0.6/index.html)
