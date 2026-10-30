# Image-level metadata and Analysis coloring

## Implementation status (2026-10-20)

Implemented end to end. Blockflow owns typed atomic Zarr v2/v3 metadata IO; `imaging_nedal`
ships explicit migration data and typed producer arguments; ROZT exposes revision checked metadata
GET/PUT endpoints and compact editors in the file list and loaded image card; collection manifest v2
stores one metadata snapshot per dataset source and exposes dataset scoped virtual columns; existing
Nedal PCA and UMAP manifests were refreshed without rewriting their Parquet partitions; Analysis
supports categorical coloring, counts, a color blind safe legend, and source image metadata details.
The initial Nedal keys are `genotype`, `replicate`, and `series`, with genotype values exactly `WT`
and `dTubulin`.

Status: design ready for implementation  
Scope: ROZT, Blockflow, `imaging_nedal`, and cross-dataset Analysis collections  
Date: 2026-10-20

## Goal

Store small, typed facts about an image once, next to that image, and make those facts available
as virtual columns in cross-dataset Analysis. For the Nedal data, the first use is coloring the
existing PCA/UMAP points by the two experimental conditions `WT` and `dTubulin`.

The design must also provide a simple metadata editor for any image. It must not copy the same
condition string into every object row, and it must preserve the portability and reproducibility
of a published Analysis collection.

## Decision summary

1. **The image group is authoritative.** Typed user metadata is stored in the root attributes of
   the actual multiscale image group, under the namespaced key `rozt:imageMetadata`. For Zarr v2
   this is a top-level key in `.zattrs`; for Zarr v3 it is a key in `zarr.json.attributes`.
2. **Use standard NGFF fields when they describe the fact.** Axes, physical transforms, channel
   display settings, image names, labels, plates, wells, and acquisitions remain in their
   respective NGFF fields. Experimental condition, genotype, treatment, replicate, and similar
   key/value facts go in the ROZT extension because released NGFF has no general image-level
   experimental-property schema.
3. **Do not create one metadata column per object on disk.** A collection snapshots the metadata
   document once in each `CollectionSource`. Its logical schema exposes selected properties as
   dataset-scoped columns. Query code joins a source's scalar value to its rows in memory.
4. **Collection snapshots are reproducible.** Editing an image does not silently alter an existing
   analysis artifact. Analysis reports a stale metadata snapshot and offers a lightweight
   “Refresh image metadata” operation that atomically updates the manifest without rebuilding
   object Parquet partitions or recomputing PCA/UMAP coordinates.
5. **Coloring is typed.** Numeric image properties use a continuous scale. Categorical and Boolean
   properties use a stable category palette and legend. Strings are not colorable unless the
   property is explicitly declared categorical.
6. **One implementation owns metadata IO.** Blockflow provides the typed document plus the
   v2/v3 read, lock, compare, and atomic-write functions. ROZT and processing programs call that
   implementation rather than editing JSON independently.

## Standards assessment

Zarr is the correct standards-level extension point. The Zarr v2 specification says array and
group custom attributes are arbitrary JSON key/value pairs with application-specific meaning.
Zarr v3 likewise defines `attributes` as arbitrary JSON user metadata. See the official
[Zarr v2 attributes specification](https://zarr-specs.readthedocs.io/en/latest/v2/v2.0.html#attributes)
and [Zarr v3 core specification](https://zarr-specs.readthedocs.io/en/latest/v3/core/index.html#attributes).

The current released OME-Zarr specification is 0.6. It standardizes image structure and coordinate
systems, multiscales, transitional `omero` channel/display metadata, labels, HCS plates and wells,
and scenes. It does not define a general standalone-image condition/genotype/treatment map. See
the official [OME-Zarr 0.6 specification](https://github.com/ome/ngff-spec/blob/main/index.md) and
[version index](https://ngff.openmicroscopy.org/specifications/index.html).

OME-XML has `MapAnnotation`, but manufacturing or rewriting `OME/METADATA.ome.xml` solely to hold
these values would couple ordinary image metadata to the transitional bioformats2raw layout and
would not make it directly discoverable in a normal multiscale image group. ROZT should import
relevant OME-XML map annotations when available in the future, but should not make OME-XML its
writable store. The official OME model documentation describes
[structured and map annotations](https://docs.openmicroscopy.org/ome-model/6.1.0/developers/using-ome-xml.html).

The draft OME-NGFF RFC 8 proposes prefixed custom attribute keys such as
`neuroglancer:shader`. `rozt:imageMetadata` follows that direction, but ROZT must treat RFC 8 as a
draft and must not write its proposed collection/node layout as if it were released. See
[RFC 8: Collections and Extensibility](https://ngff.openmicroscopy.org/rfc/8/index.html).

### Standard fields versus the ROZT extension

| Fact | Storage |
|---|---|
| Axis names, units, scale, translation | NGFF multiscales/coordinate metadata |
| Channel label, color, window, active state | NGFF `omero` metadata where present |
| Human-readable multiscale/image name | NGFF multiscale name and existing `omero.name` where applicable |
| Plate layout, well, field, acquisition identity | NGFF `plate` and `well` metadata |
| Label source and label display properties | NGFF image-label/labels metadata |
| Condition, genotype, treatment, replicate, donor, batch, free image tags | `rozt:imageMetadata` |
| Processing provenance already owned by a result/table | Existing result/table provenance, not copied into image metadata |

Do not model the standalone Nedal images as a fake plate or acquisition merely to gain metadata
fields. If these images are later published in a real NGFF collection, collection-level metadata
can complement the image-local properties.

## Disk contract

### Document shape

Example for a Zarr v3 image group:

```json
{
  "zarr_format": 3,
  "node_type": "group",
  "attributes": {
    "ome": { "version": "0.6", "multiscales": [] },
    "rozt:imageMetadata": {
      "schemaVersion": 1,
      "properties": {
        "condition": {
          "type": "categorical",
          "value": "WT",
          "displayName": "Condition"
        },
        "replicate": {
          "type": "integer",
          "value": 1,
          "displayName": "Replicate"
        }
      },
      "provenance": {
        "writer": "imaging-nedal",
        "updatedAtMs": 1792447200000
      }
    }
  }
}
```

`ImageMetadataProperty` is a tagged value with these types:

| Type | JSON value | Analysis behavior |
|---|---|---|
| `categorical` | string | discrete color palette and category legend |
| `string` | string | shown and searchable; not colorable by default |
| `boolean` | Boolean | two-category palette |
| `integer` | signed 64-bit integer | numeric color scale and range query |
| `float` | finite double | numeric color scale and range query |

Every property may carry `displayName`, `unit`, and a short `description`. Keys are stable machine
identifiers matching `[a-z][a-z0-9_.-]*`; labels can change without changing the key. Null is not a
stored value: delete a property to make it absent. Non-finite floats, arrays, objects as values,
and duplicate case-folded keys are rejected. The first version deliberately excludes nested
arbitrary JSON so collection schemas remain predictable.

`schemaVersion` is required. `provenance` is descriptive and optional. A revision is **not** stored
inside the document; readers compute `image-metadata-sha256:<digest>` from canonical JSON. This
avoids a self-referential revision and lets metadata written by Blockflow, ROZT, or another
conforming producer participate in optimistic concurrency.

### Ownership and location

Metadata is attached to the resolved multiscale image group, not blindly to the outer
bioformats2raw container and not to an object table or label group. `OmeVolumePyramid::image_root()`
already identifies this location for Blockflow producers. A multi-series container may therefore
have different properties for each image.

ROZT preserves every unknown Zarr and NGFF attribute byte-for-value at the JSON-value level. A
metadata save only replaces `rozt:imageMetadata`. It must never reconstruct `ome`, `multiscales`,
`omero`, or third-party keys from partial typed representations.

### Atomicity and concurrency

Blockflow adds an `image_metadata` module with:

```rust
pub struct ImageMetadataDocument { /* schema_version, properties, provenance */ }
pub struct ImageMetadataSnapshot { pub document: ImageMetadataDocument, pub revision: String }

pub fn read_image_metadata(image_group: &Path) -> Result<ImageMetadataSnapshot>;
pub fn replace_image_metadata(
    image_group: &Path,
    expected_revision: Option<&str>,
    replacement: &ImageMetadataDocument,
) -> Result<ImageMetadataSnapshot>;
```

The writer acquires one image-local lock, rereads metadata after locking, compares the expected
revision, writes a temporary file beside `.zattrs`/`zarr.json`, flushes it, and renames it. It
preserves the original Zarr version and all unrelated attributes. A conflicting editor receives a
typed conflict; a read-only dataset receives a clear read-only result. No-op replacement returns
the existing revision and does not rewrite the file.

ROZT should split image metadata revision from pixel/display revision. Editing `condition` must
invalidate metadata descriptors and Analysis staleness checks, but must not evict decoded pixel
chunks or browser/WebGPU tile residency. The current `zarr_metadata_revision` includes root
metadata and would otherwise discard useful pixel caches after every metadata edit.

## Producer integration

### Blockflow

The new Blockflow module is the sole low-level implementation. Compiled processing programs can
accept typed metadata in their own configuration and call it before or after publishing a result.
The API must accept a document or patch structure, not an untyped JSON string.

For batch jobs, metadata travels in the existing Serde job payload. A common optional field can be
used by image-producing jobs:

```rust
pub image_metadata: Option<ImageMetadataPatch>
```

Jobs that only produce labels/tables do not implicitly copy metadata into those outputs. They
write image metadata only when the job contract explicitly requests it.

### `imaging_nedal`

Add repeatable typed CLI/config input rather than guessing biology from a filename, for example:

```text
--image-metadata condition:categorical=WT
--image-metadata replicate:integer=1
```

`imaging_nedal/src/main.rs` parses this into Blockflow's shared type, and the publication path in
`imaging_nedal/src/output.rs` writes it through `blockflow::image_metadata`. This makes the same
facts available whether the program is invoked directly or packaged as a ROZT job.

For the existing Nedal stores, use a one-time explicit mapping file and a dry-run/apply command.
The initial condition values should be exactly `WT` and `dTubulin`, matching the known source
groups. Do not silently translate `dTubulin` to `KO` until that scientific interpretation is
confirmed. The mapping may also state `replicate` and `series`, but production code must not infer
them from names.

Example mapping:

```json
{
  "ND_WT_1_s1.ome.zarr": { "condition": "WT", "replicate": 1, "series": 1 },
  "ND_dTubulin_1_s1.ome.zarr": { "condition": "dTubulin", "replicate": 1, "series": 1 }
}
```

The importer reports unmatched datasets, duplicate entries, and type disagreements before any
write. The applied values can then be inspected and corrected in ROZT.

## ROZT metadata API and editor

### Shared protocol types

Put request and response types in `newvolim-protocol`; server and UI both import them. Use tagged
Serde enums, `camelCase`, and `deny_unknown_fields`. Do not duplicate a hand-written browser wire
type. This keeps property types and conflict responses checked by Rust on both sides.

Endpoints:

```text
GET /v1/datasets/{dataset}/metadata
PUT /v1/datasets/{dataset}/metadata
```

The GET response contains the dataset ID, metadata revision, writable flag, typed custom document,
and a read-only summary of standard NGFF fields that ROZT already understands. The PUT request
contains `expectedRevision` and the replacement custom document. Dataset names resolve through the
existing registry; no request accepts a filesystem path. A stale revision returns HTTP 409 with
the current revision. Add both operations to `access_policy.rs`; GET is read, PUT is write.

After a successful PUT, invalidate only the metadata cache, refresh the open dataset descriptor,
and rescan collection staleness. Do not rescan the entire dataset tree and do not close image
sessions.

### Editor placement

Use one modal editor reachable from two places:

- **Loaded image:** “Edit metadata…” in the primary image card's `…` menu in the right sidebar.
- **File listing:** “Edit metadata…” in a dataset row's `…` menu, so metadata can be prepared
  before opening pixels or building a collection.

Do not add a permanently expanded sidebar block. The user has repeatedly requested less sidebar
padding and fewer always-visible controls.

The dialog contains a compact table with key, display name, type, value, and optional unit. It has
Add and Delete row actions, shows standard NGFF facts separately as read-only, and validates before
Save. It does not expose the complete `zarr.json` as an editable JSON textarea. If another writer
won the revision race, keep the user's draft, show the changed server values, and offer an explicit
reload or field-level reapply.

## Collection storage without per-object duplication

### Manifest version 2

Extend `CollectionSource` with one snapshot per source:

```rust
pub image_metadata_revision: Option<String>,
pub image_metadata: BTreeMap<String, ImageMetadataProperty>,
```

Extend `CollectionColumn` with:

```rust
pub scope: CollectionColumnScope, // Observation or Dataset
```

Add `CollectionColumnRole::ImageMetadata`. A dataset-scoped column records its data type, unit,
nullability, display name, and the deterministic union of categories across sources. Its values are
absent from `observations/dataset_id=.../part-000.parquet`.

The builder snapshots metadata after the ROZT server resolves every dataset. Server-side hydration
overwrites any client-supplied resolved snapshot, just as it currently resolves object-table
revisions. The worker receives the typed snapshot in its durable job payload and publishes it in
`collection.json`. This avoids giving the worker additional arbitrary paths and makes a retry use
the same input facts.

Manifest readers continue to accept version 1 with `scope = Observation` and no source metadata;
new builders emit version 2. Validation rejects:

- one logical key with different scalar types across sources;
- conflicting non-empty units;
- a dataset-scoped key colliding with an observation column;
- categorical values missing from the declared category dictionary;
- image metadata presented as PCA/UMAP feature columns.

### Logical join

`CollectionQueryEngine` resolves a requested column through a single accessor:

```rust
fn value(source: &CollectionSource, row: &Row, column: &CollectionColumn)
    -> Result<Option<CollectionScalar>, String>;
```

For `Observation`, it reads the Parquet field. For `Dataset`, it reads the source snapshot. Existing
row iteration therefore gains an O(1) scalar lookup and no extra disk IO. Numeric metadata
histograms can be optimized further by adding each source's row count to one bin rather than
visiting its rows. Embedding sampling attaches a compact category index or numeric value to each
returned point; it never repeats strings over the wire.

The collection manifest is the Analysis query authority. The query path must not fan out to every
source image on each request. That preserves portable artifacts and avoids turning a color change
into many metadata reads.

### Refresh and staleness

When ROZT opens a collection, compare each source's snapshot revision with the registry's cached
current image metadata revision. The Analysis header can say, for example, “Metadata changed in 3
of 25 images”. Existing colors remain reproducible until the user chooses **Refresh image
metadata**.

Refresh is a small durable collection operation that:

1. resolves and snapshots current source metadata;
2. rebuilds only dataset-scoped column declarations and category dictionaries;
3. preserves source object-table revisions, observation partitions, embeddings, display recipes,
   and provenance, while recording a metadata-refresh provenance entry;
4. validates and atomically replaces `collection.json` last;
5. asks the collection catalog to reload that one artifact.

If an object-table revision changed, refresh refuses and directs the user to rebuild the collection.

## Analysis UI and color protocol

The current Analysis control only offers numeric measurement-like columns, and
`EmbeddingPoint.color_value` only carries `f64`. Extend the response contract instead of assigning
colors from string hashes independently in JavaScript.

Recommended shape:

```rust
pub enum CollectionColorEncoding {
    Numeric { minimum: f64, maximum: f64 },
    Categorical { categories: Vec<CollectionCategory> },
}

pub struct CollectionCategory {
    pub value: String,
    pub display_name: String,
    pub color_srgb: [u8; 3],
}

pub struct EmbeddingPoint {
    // existing identity, locator, coordinates
    pub color_value: Option<f64>,
    pub color_category: Option<u32>,
}
```

`EmbeddingSample` carries one optional encoding. Exactly one point color field is populated. The
server validates the requested column is colorable and derives categorical indices from the
manifest dictionary. Categories are sorted deterministically by stored value. Colors come from a
color-blind-safe qualitative palette (start with Okabe-Ito blue and orange for the two Nedal
conditions), then a deterministic extended palette. Missing values use neutral gray and appear in
the legend as “Missing”.

Analysis changes:

- The **Color** selector groups “Object measurements” and “Image metadata”.
- `condition` appears under Image metadata and colors all points from each source consistently.
- A categorical legend shows count and color for `WT` and `dTubulin`.
- Hover/selection details show a compact image-metadata table as well as object measurements.
- The numeric histogram/range gate remains numeric. Categorical filtering can follow as a small
  checkbox legend feature; it is not required to make metadata coloring useful.
- Image metadata is never included by “all features” PCA/UMAP selection. It must be selected only
  as a grouping/coloring field, unless a future job explicitly defines a categorical encoder.

## Existing code and concrete changes

### Blockflow repository

- `src/image_metadata.rs` (new): typed schema, canonical digest, v2/v3 readers, validation,
  optimistic lock, and atomic replacement.
- `src/lib.rs`: export the module.
- `src/ome_zarr.rs`: expose/standardize resolution of the real multiscale image root for metadata
  attachment; do not duplicate JSON mutation here.
- `src/analysis_artifact.rs`: no observation-format change; optionally add atomic manifest replace
  used by metadata refresh.

### `imaging_nedal` repository

- `src/main.rs`: repeatable typed `--image-metadata` input or mapping-file option.
- `src/output.rs`: call Blockflow's metadata writer during publication.
- Add a checked-in example mapping and a dry-run migration command/script for the existing 25
  `ND_WT_*` and `ND_dTubulin_*` image groups.

### ROZT protocol

- `crates/newvolim-protocol/src/lib.rs` or a new `image_metadata.rs`: shared metadata document,
  property enum, snapshot, replace request, and conflict response.
- `crates/newvolim-protocol/src/collection.rs`: manifest v2 source snapshots,
  `CollectionColumnScope`, `ImageMetadata` role, category/color response types, and validation.

### ROZT server

- `crates/newvolim-server/src/main.rs`: metadata GET/PUT routes, per-dataset metadata cache and
  lock integration, collection-job source hydration, targeted invalidation, and lightweight
  refresh submission.
- `crates/newvolim-server/src/access_policy.rs`: read/write operation declarations.
- `crates/newvolim-server/src/bin/rozt-job-runner.rs`: emit virtual dataset columns in the manifest
  without adding Arrow/Parquet arrays; implement collection metadata refresh or share a helper.
- `crates/newvolim-server/src/collection_store.rs`: typed logical value accessor, categorical color
  encoding, metadata histogram optimization, and staleness comparison.
- `crates/newvolim-server/src/job_store.rs`: bump the build-collection definition version and add
  the metadata-refresh definition if it is implemented as a separate durable job.

### ROZT UI

- `crates/newvolim-ui/src/api.rs`: URL helpers only; import all metadata wire types from protocol.
- `crates/newvolim-ui/src/app.rs`: metadata modal and launch actions in `LayerCard` and the file
  tree; grouped Analysis color selector, legend, details table, stale banner, and refresh action.
- `crates/newvolim-ui/style.css`: compact modal table and categorical legend styles.

The existing `DatasetImageDescriptor` should carry the metadata summary and metadata revision, or
the resource pool should cache the dedicated GET response beside it. Do not put user metadata into
immutable pixel tile keys.

## Implementation order

### Phase 1 — typed storage and editor

1. Implement and test Blockflow's metadata document and atomic v2/v3 IO.
2. Add shared ROZT protocol types and GET/PUT endpoints.
3. Add the modal editor in the file tree and primary image menu.
4. Separate metadata invalidation from pixel cache invalidation.

Exit condition: `condition=WT` can be added, edited, removed, and reread on a v2 or v3 image
without changing unrelated metadata or evicting image tiles; concurrent stale writes get 409.

### Phase 2 — producers and Nedal migration

1. Add typed metadata arguments to `imaging_nedal` through Blockflow's API.
2. Prepare and dry-run the explicit Nedal mapping.
3. Apply it to the current image groups and verify the 25 expected datasets have exactly one of
   `WT` or `dTubulin`.

Exit condition: metadata is present on all intended Nedal multiscale image groups and visible in
ROZT's editor. No filename inference remains in normal publication code.

### Phase 3 — collection virtual columns and coloring

1. Emit manifest v2 source snapshots and dataset-scoped logical columns.
2. Update query code and categorical embedding color responses.
3. Add grouped Color controls and legend in Analysis.
4. Rebuild or refresh `nedal-all-features-pca` and any corresponding UMAP collection.

Exit condition: selecting Color → Image metadata → Condition immediately shows stable, visibly
different WT and dTubulin colors; the Parquet partitions remain unchanged and contain no repeated
condition column.

### Phase 4 — explicit refresh

1. Add stale comparison and the lightweight refresh action.
2. Refuse refresh on changed object-table revisions.
3. Record refresh provenance and reload only the affected collection.

Exit condition: editing one image's condition leaves an open collection reproducible, shows it as
stale, and an explicit refresh updates the category coloring without recomputing PCA/UMAP.

## Focused validation

Avoid a broad test campaign. The following checks cover the material contracts:

1. One v2 and one v3 fixture retain unrelated `ome`, `omero`, and unknown attributes byte-equivalent
   as parsed JSON after a metadata save.
2. Two writers using the same revision produce one success and one conflict.
3. Editing metadata does not change the pixel-resource revision or clear a warm tile-cache entry.
4. A two-source collection with ten and twenty rows stores `WT` and `dTubulin` once per source,
   reports histogram/category counts 10 and 20, and returns only compact category indices per point.
5. The collection's observation Parquet schema has no `condition` field.
6. “All features” PCA/UMAP excludes dataset-scoped metadata.
7. The Nedal mapping dry run reports all intended datasets, and the resulting Analysis legend has
   exactly the expected conditions plus Missing only if a source genuinely lacks metadata.

## Deferred extensions

- Controlled vocabularies and ontology identifiers for property values.
- Import/export of OME-XML `MapAnnotation` and archive metadata.
- Collection-context metadata following a future released successor of NGFF RFC 8.
- Multi-valued tags and categorical checkbox gating.
- Server-state metadata overlays for read-only remote datasets. The portable image-group document
  remains authoritative when both exist.

