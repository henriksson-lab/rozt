# Cross-Dataset Analysis Workspace Plan

## Purpose

ROZT must support analysis of segmented objects drawn from many image datasets. An external
program or a Blockflow job may extract measurements or learned feature vectors, build UMAP,
PCA, or another projection, and publish the result back to ROZT. A user must then be able to
select an observation in that analysis and inspect the corresponding object in its source image,
with useful channel settings and spatial padding.

This feature is a first-class cross-dataset analysis workspace. It is not owned by whichever
image happens to be open. The embedding, gates, selection, and analysis layout remain stable
while an image pane changes its source dataset.

## Design principles

1. Source images remain independently usable and authoritative for pixels, masks, spatial
   coordinates, dataset-local measurements, and annotation edits.
2. Each cross-dataset analysis is a self-contained collection artifact. ROZT does not require one
   monolithic observation database.
3. Stable composite object identities join analysis rows to source objects. Numeric label IDs are
   never assumed to be globally unique.
4. The collection materializes the columns needed for interactive analysis. Interactive filters do
   not fan out across many OME-Zarr object tables.
5. The large collection files live outside SQLite. SQLite is a small, rebuildable discovery catalog.
6. Logical protocol types are independent of Parquet, Lance, AnnData, or another physical backend.
7. Persistent workspace specifications are separate from runtime controllers, caches, and pending
   requests.
8. Existing ROZT scatter, gating, image rendering, bookmarks, and dataset caches are reused.

## Storage ownership

### Source dataset

Each OME-Zarr owns:

- pixels and multiscale pyramids;
- label volumes and segmentation edit state;
- dataset-local object tables and identity mappings;
- authoritative spatial coordinates and transformations;
- dataset-local measurements and annotation provenance.

### Analysis collection

Each collection is stored as a directory under one of the configured analysis roots:

```text
immune-cells.rozt-analysis/
    collection.json
    observations/
        dataset_id=image-a/part-000.parquet
        dataset_id=image-b/part-000.parquet
    embeddings.parquet          # optional when kept separate from observations
    vectors.lance/              # optional nearest-neighbour backend
    thumbnails/                 # optional derived cache
```

The observation data is partitioned by source dataset. A worker can produce one partition at a
time, and a changed source can be recomputed without rewriting the other partitions.

The collection materializes:

- the source object reference;
- cached centroid and bounding box;
- selected measurement columns;
- classifications and population columns;
- two- or three-dimensional embedding coordinates;
- feature vectors or a reference into an optional vector store;
- source, feature model, and embedding provenance.

This duplication is derived data. Source object tables remain authoritative. Every partition pins
the source revision from which it was produced.

### Discovery catalog

ROZT stores only operational metadata in SQLite:

- collection ID and display name;
- manifest path or URI;
- owner and creation time;
- source dataset IDs;
- status and last observed revision.

The catalog can be rebuilt by scanning `*.rozt-analysis/collection.json` below configured analysis
roots. Large measurements, embeddings, and vectors do not live in SQLite.

### Portable resource references

Collection manifests use stable dataset IDs and logical resource references. Paths and remote URIs
are resolved through the server's configured dataset registry. Moving a storage root therefore does
not require rewriting every observation row.

## Stable identity

Add a shared protocol type equivalent to:

```rust
pub struct ObjectRef {
    pub dataset_id: DatasetId,
    pub table_id: ObjectTableId,
    pub identity_domain: IdentityDomain,
    pub object_id: u64,
    pub timepoint: Option<u32>,
}
```

`ObjectRef` is the authoritative cross-dataset identity. A collection may cache a locator:

```rust
pub struct ObjectLocator {
    pub centroid_xyz: [f64; 3],
    pub bounds_min_xyz: [f64; 3],
    pub bounds_max_xyz: [f64; 3],
}
```

The locator provides one-round-trip navigation. On a source revision mismatch, ROZT resolves the
object again through `ObjectRef`, marks stale derived data visibly, and prevents destructive bulk
operations whose identities cannot be resolved.

## Collection manifest and schema

The manifest records:

- schema version, collection ID, and display name;
- observation count and physical table locations;
- source datasets, object tables, identity domains, and revisions;
- typed column definitions, units, categorical dictionaries, and semantic roles;
- named embeddings and their coordinate columns;
- optional feature-vector stores and dimensions;
- feature extractor, model revision, normalization, and input channel mapping;
- embedding algorithm, parameters, and random seed;
- dataset display recipe references;
- producing job and creation provenance.

Unknown fields are tolerated according to the manifest versioning rules. Required fields and typed
columns are validated before a collection is made available.

## Storage and query backends

The first backend uses Arrow record batches over partitioned Parquet files. It supports projection,
predicate filtering, categorical dictionaries, dataset partition pruning, and paged observation
lookup.

Define the backend boundary in a reusable non-UI crate:

```rust
pub trait CollectionQueryEngine {
    fn schema(&self) -> &CollectionSchema;
    fn query(&self, request: &ObservationQuery) -> Result<ObservationBatch>;
    fn lookup(&self, object: &ObjectRef) -> Result<Option<Observation>>;
    fn embedding(&self, request: &EmbeddingQuery) -> Result<EmbeddingBatch>;
    fn nearest_neighbors(
        &self,
        request: &NeighborQuery,
    ) -> Result<Option<NeighborBatch>>;
}
```

The initial Parquet backend may return `None` for nearest-neighbour queries. A Lance or other vector
backend can implement that capability later without changing the browser protocol or pane model.
A stored UMAP requires only numeric columns and does not require a vector database.

AnnData Zarr and SpatialData are interoperability adapters. They are import and export formats,
not the runtime contract. Their observation tables and `obsm` embeddings map into the collection
schema, with explicit ROZT source-object references added during import.

## Display recipes and crops

Full channel settings are not repeated per observation. A named `ImageDisplayRecipe` contains:

- channels referenced by stable channel ID or semantic name;
- color, inversion, visibility, and contrast ranges;
- projection and plane defaults;
- label and object overlay settings;
- crop padding policy.

Recipe resolution order is:

1. collection recipe for the source dataset;
2. named dataset default;
3. automatic dataset defaults;
4. an optional observation override for exceptional cases.

A crop policy fits the object bounding box, applies a configurable multiplier, and enforces a
minimum padding in physical units. Crops are normally rendered from the source image on demand.
Optional crop or thumbnail caches are keyed by source revision, `ObjectRef`, bounds, resolution,
and display recipe revision.

## Workspace and pane model

Add a top-level `Analysis` workspace page keyed by collection ID. Its default layout is a horizontal
embedding and source-image split on wide screens and a vertical split on narrow screens. Optional
panes include histograms, a feature table, statistics, and a crop gallery.

Persist a workspace document separately from runtime state:

```rust
pub struct WorkspaceDocument {
    pub resources: ResourceBindings,
    pub layout: PaneTree,
    pub coordination: CoordinationSpec,
}

pub enum PaneSpec {
    Image {
        target_scope: CoordinationScopeId,
        recipe: Option<DisplayRecipeRef>,
    },
    Embedding {
        collection: CollectionId,
        embedding: EmbeddingId,
        scopes: EmbeddingScopes,
    },
    Histogram { /* typed bindings */ },
    GateEditor { /* typed bindings */ },
    CropGallery { /* typed bindings */ },
    Volume3D { /* typed bindings */ },
}
```

Runtime controllers own mutable resources:

- `DatasetController`: metadata, image requests, rendering, labels, and source-object resolution;
- `CollectionController`: schema, queries, embedding samples, gates, and object lookup;
- `DatasetControllerPool`: an LRU pool that retains recently visited source datasets and their
  render caches;
- `CoordinationStore`: typed shared state published and consumed by panes.

Initial coordination values include:

- selected object and selected object set;
- active population or gate query;
- color encoding and range;
- target image focus and display recipe;
- active timepoint;
- hover object.

The implementation can retain a typed Rust `PaneSpec` enum. A dynamic plugin registry is not needed
for the first version. Pane components must stop depending on an implicit single global dataset
session and instead consume explicit resource and coordination bindings.

## Interaction flow

Selecting an embedding point performs the following typed transition:

1. The embedding renderer publishes an `ObjectRef`.
2. `CollectionController` returns its cached locator and source revision.
3. The workspace obtains the source `DatasetController` from the controller pool.
4. The image pane applies the resolved display recipe.
5. It focuses the object bounds with physical padding.
6. It selects and outlines the source mask or object.
7. Image and mask data load progressively through the existing render state machine.

The embedding pane stays mounted. Opening the source dataset in a normal image tab is a secondary
action. A multi-selection can feed a crop-gallery pane without changing the primary image until a
crop is activated.

## Reuse of existing ROZT systems

- Extract the current FACS scatter, density grid, deterministic sampling, gates, colors, and
  selection into collection-capable components.
- Treat a dataset-local object table as a one-source collection so the current FACS view and the new
  cross-dataset workspace use the same query and rendering logic.
- Reuse `ViewerSnapshot` as the basis of named image display recipes, while keeping collection
  membership and provenance outside the snapshot.
- Generalize the existing dataset tab cache into `DatasetControllerPool`.
- Use the tile render state machine for dataset changes and object focus so stale responses cannot
  replace a newer target.
- Extend Blockflow job viewer links to open a collection workspace as well as a dataset.

## Browser and server endpoints

Introduce versioned endpoints for:

- listing and rescanning collections;
- fetching a collection manifest and schema;
- querying column ranges, categories, and histograms;
- fetching an embedding density grid and deterministic sample;
- exact gate evaluation and population counts;
- resolving one or many `ObjectRef` values;
- requesting nearest neighbours when supported;
- opening or saving an analysis workspace document.

Browser responses remain view-oriented and bounded. They do not expose physical Parquet row groups
or vector-store details.

## Blockflow integration

Implemented in the collection job: existing coordinates can still be imported, while PCA and
UMAP are computed from explicitly selected numeric columns through `blockflow-embedding`. Both use
one global z-score normalization across source partitions. PCA records its explained variance;
UMAP uses PCA preprocessing, HNSW approximate neighbours, and the `umap-rs` fuzzy graph and layout
optimizer. The manifest records columns, normalization statistics, algorithm parameters, and
implementation names.

Add compiled Blockflow job types that can:

- gather observations from any number of source datasets;
- extract selected measurement columns;
- compute model feature vectors;
- compute UMAP, PCA, or another embedding;
- write one partition per source dataset;
- validate and atomically publish the final collection manifest;
- return an analysis-workspace viewer link.

Job payloads use stable dataset and table references plus serializable model, channel, feature, and
output specifications. Local and future SLURM runners write the same artifact. Cancellation removes
unpublished temporary partitions and any other outputs owned by that run.

## Editing and bulk operations

Gating is initially analysis state. Applying a population to source review state, such as setting
`toggled`, is an explicit Blockflow job. It groups `ObjectRef` values by source dataset, validates
their pinned revisions and identities, records partial failures, and preserves an audit trail.

Collection rows are not silently rewritten when a source mask changes. The collection becomes
stale and can be incrementally rebuilt for that dataset partition.

## Delivery stages

### Stage 1: Protocol and storage boundary

- Add IDs, `ObjectRef`, locators, schemas, manifests, recipes, queries, and workspace-link protocol
  types with consistent Serde naming.
- Add manifest validation and path-safe collection discovery.
- Add configurable analysis roots and a rebuildable collection catalog.
- Add a Parquet-backed query-engine crate or module.

### Stage 2: Collection API and basic browser

- Add collection list, manifest, schema, embedding sample, and object lookup endpoints.
- Add an Analysis entry to the main workspace and collection listing.
- Render an embedding using the existing scatter canvas.
- Support hover, single selection, shift multi-selection, and coloring by a column.

### Stage 3: Linked source image

- Separate persistent pane specs from runtime pane state.
- Add explicit pane resource bindings and typed coordination values.
- Add `DatasetControllerPool` and a dataset-bound image pane.
- Resolve an embedding selection to its source object, focus its padded bounds, and visibly select
  it while preserving the embedding state.
- Add crop gallery support for multi-selection.

### Stage 4: Unified analysis tools

- Run existing histogram and gating behavior through `CollectionQueryEngine`.
- Treat current dataset-local FACS data as a one-source collection.
- Add exact full-population gates, shared color encodings, and saved analysis workspaces.

### Stage 5: Blockflow production

- Add jobs that build and incrementally rebuild collection partitions.
- Publish manifests atomically and register them with ROZT.
- Carry model, normalization, source, and embedding provenance.
- Add cancellation cleanup and collection viewer links.

### Stage 6: Interoperability and vector search

- Add AnnData Zarr and SpatialData adapters.
- Add an optional vector query backend and nearest-neighbour UI.
- Add export of selected populations and portable workspace configurations.

## Acceptance criteria

- A collection can reference objects in at least two independently openable OME-Zarr datasets.
- ROZT discovers collections without listing every one on the command line.
- A UMAP point can switch the linked image pane to another dataset and focus the correct object.
- Embedding camera, gates, colors, and selection survive source-image changes and tab switches.
- Source images with differing channel layouts receive appropriate named display recipes.
- Multi-selection can show crops from multiple datasets.
- Filtering and histogram requests use central materialized columns and do not scan every source
  image table.
- Source revision changes are detected and shown as stale rather than silently returning a wrong
  object.
- A Blockflow job can publish a valid collection and return a link that opens its workspace.
- The collection format remains usable without the optional vector backend.

## Deliberately deferred

- A universal global object database.
- Arbitrary user-supplied code execution beyond the existing approved job model.
- A dynamic third-party pane plugin ABI.
- Live collaborative editing of the same analysis workspace.
- Mandatory storage of generated crops or thumbnails.

## Implementation status (2026-10-19)

The first usable collection path is implemented:

- `newvolim-protocol::collection` is the single camel-case contract for stable object references,
  locators, typed columns, manifests, display recipes, range predicates, histograms, embedding
  queries, and collection-producing job payloads.
- ROZT discovers `*.rozt-analysis` artifacts recursively without descending into Zarr chunk trees.
  It keeps a rebuildable SQLite discovery catalog while observation data stays in Parquet.
- `CollectionQueryEngine` separates logical histogram, filtered embedding, and exact lookup requests
  from the Parquet implementation. Browser responses are bounded; exact gate counts scan only the
  collection's materialized partitions.
- The Analysis workspace provides a canvas embedding, hover, click and Shift-click selection,
  measurement coloring, one-dimensional range gates, rectangle embedding gates, and a crop gallery.
  The source crop follows `ObjectRef`, uses the source dataset's named display recipe, and reports a
  stale source-table revision. Workspace gates, colors, and selection are versioned in browser
  storage and survive ordinary dataset-tab switches and reloads.
- The compiled `analysis.build-collection` job accepts any number of registered source datasets,
  validates every table and column before launch, writes Zstd Parquet partitions, publishes the
  manifest last, cleans unpublished staging output on cancellation, and returns an Analysis link.
  Submission captures a named display recipe for every source dataset so different channel layouts
  retain their own settings.
- Blockflow owns the storage-neutral `AnalysisArtifactPlan`: safe deterministic partition names,
  partition preparation, and manifest-last publication. ROZT owns its collection schema and Parquet
  encoding. Local workers and future SLURM workers therefore share the same artifact boundary.
- Collection crop URLs include the pinned source revision, locator lookups are cached after sampling,
  and Parquet readers stream from files instead of loading complete partitions into byte buffers.

The optional AnnData Zarr/SpatialData import adapters and optional vector nearest-neighbour backend
remain Stage 6 extensions. They do not change the collection protocol or the implemented acceptance
path, and collections work without either backend as required above.

