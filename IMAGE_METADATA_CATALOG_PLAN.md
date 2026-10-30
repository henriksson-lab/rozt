# Image metadata catalog, bulk editing, and search

Status: implemented  
Date: 2026-10-21  
Scope: ROZT file browser, server catalog API, and Blockflow OME-Zarr image-group resolution

## Implementation status (2026-10-21)

Implemented end to end. Blockflow now resolves 2D or 3D OME-Zarr v2/v3 image groups without
opening a volume. ROZT builds a bounded-parallel, in-memory metadata catalog during discovery,
serves key/value summaries with dataset rows, supports revision-checked bulk set/remove, and keeps
the cache current after edits. The file page is a tree table with stable checkbox selection,
persisted metadata columns, name/path search, stacked presence/absence/equality filters, and a
separate metadata-only refresh. The single-image editor reloads on every open and preserves and
edits descriptions.

## Goal

Make typed image metadata useful across a collection of datasets, rather than only through the
single-image editor. A user must be able to:

1. edit metadata on 2D and 3D OME-Zarr images;
2. select many images and set or remove one typed property in one operation;
3. find images that have a key, or have a key with a particular value; and
4. show chosen metadata properties as columns while retaining the disk directory tree.

The image group's `rozt:imageMetadata` document remains authoritative. The catalog is a derived
index and must never become a second source of truth.

## Current failure and immediate repair

`GET /v1/datasets/2079_R1/metadata` currently calls
`OmeVolumePyramid::open(root, 0, 0)` only to obtain `image_root()`. That type is specifically a
`[z,y,x]` volume adapter and rejects the valid 2D axes `[y,x]` with `OME image has no z axis`.
Metadata ownership does not depend on dimensionality.

Extract Blockflow's existing image-group location logic into a public, dimension-neutral function,
for example:

```rust
pub fn resolve_ome_image_group(root: impl AsRef<Path>) -> Result<PathBuf>;
```

It locates the group containing the selected `multiscales` declaration but does not inspect or
require spatial axes. `OmeVolumePyramid::open` will call this resolver and then apply its volume
requirements. ROZT metadata GET/PUT, catalog indexing, and collection metadata refresh will call
the resolver directly. This keeps one rule for outer containers and nested image groups and avoids
inventing a one-slice Z dimension.

Add focused coverage for a Zarr v2 or v3 `[y,x]` image group and for a nested image group in an OME
container. Reading and writing `rozt:imageMetadata` must work for both 2D and 3D data.

## User interface

### Tree table

Replace the current loose row layout with one semantic tree table inside the existing file page.
It is still a directory tree: folders are collapsed initially and can be expanded independently.
Rows and columns are aligned so metadata can be compared.

Initial fixed columns:

| Column | Contents |
|---|---|
| Select | Checkbox for an image; a folder checkbox selects its descendant image rows |
| Name | Expand control, image/folder icon, and disk-relative name |
| Kind | Image, overlay, or plate information currently shown in the row |
| Metadata columns | Zero or more user-selected property keys |
| Actions | Existing `...` menu, including single-image metadata editing |

The Name column stays visible when the table scrolls horizontally. Folder rows span the metadata
area and show a selected/partially-selected checkbox. Collapsing a folder does not clear selection.
Selections are dataset IDs, independent of visible rows, sorting, expansion, and filtering.

Add a compact **Columns** control above the table. It lists known metadata keys with checkboxes and
a key search. Selected keys become columns. Cells show the typed value and unit where applicable;
absence is an empty cell, not the string `null`. Column choices are saved in the browser workspace.
The table should not render one metadata editor component for every dataset row; create one modal
at page level and give it the active dataset ID.

### Search and filtering

Keep ordinary name/path search and add metadata filters through a small filter builder:

- **has key**: property exists, regardless of value;
- **key = value**: typed equality;
- **key is absent**: useful for finding images that still need curation.

The key control offers known keys. After choosing a key, it uses that key's known type and offers
known categorical/Boolean values; string and numeric values can be entered directly. Active
filters appear as removable chips. Multiple filters use AND. A later extension can add OR groups
and numeric ranges without changing the first API contract.

Filtering retains ancestor folders of matches, with those folders expanded in the filtered result.
It does not silently alter the selection. A visible count says, for example, `18 of 143 images`.
Provide **Select visible** and **Clear selection** actions so a metadata query can directly define a
bulk edit set.

### Bulk metadata dialog

When at least one image is selected, show **Edit metadata (N)**. The dialog initially performs one
operation:

- Set property: key, type, value, optional display name, unit, and description.
- Remove property: key.

The dialog shows the number of selected images, how many already have the key, and whether existing
values/types differ. Before applying, it lists read-only or invalid targets. A confirmation is only
needed when replacing differing values or removing an existing property.

After application, keep the selection and show a compact result summary. Failed datasets remain
identifiable and retryable. Successful rows update immediately without a disk rescan.

The existing single-image editor should expose `description` as well. It must reload whenever it is
opened and preserve fields it does not modify; the current editor can retain a stale snapshot and
currently reconstructs properties with `description: None`.

## Server and protocol design

### Catalog representation

Extend the browser-safe catalog entry with a compact metadata snapshot:

```rust
pub struct DatasetCatalogMetadata {
    pub revision: String,
    pub writable: bool,
    pub properties: BTreeMap<String, ImageMetadataProperty>,
    pub error: Option<String>,
}
```

Only image entries have this field. An unreadable metadata document does not remove the dataset
from the file list; its row shows the error and remains openable. Do not expose filesystem paths.

Return catalog entries plus a derived key summary containing each key's type, display name, unit,
number present, and bounded distinct values for categorical/Boolean properties. Inconsistent types
for the same key are reported explicitly rather than guessed. This summary drives Columns, filters,
and the bulk dialog.

For the current expected catalog sizes, the browser can filter the returned compact records. Keep
the filtering predicate in a protocol/shared pure function so a paginated server query can reuse
the exact semantics if catalogs become large. Do not fetch metadata with one browser request per
row.

### Derived in-memory index

Build a server-side metadata catalog during dataset discovery, in parallel with a bounded worker
count. It reads only image-group metadata files; it never opens pixel arrays, labels, SAM models,
or object tables. Cache records by dataset ID plus the relevant `.zattrs`/`zarr.json` file identity
(mtime and size are a refresh hint, while the canonical document revision remains the correctness
token).

Update the cached record after a successful single or bulk edit. **Rescan** discovers new datasets
and refreshes changed metadata. An explicit lightweight **Refresh metadata** action can re-read the
metadata files without repeating full dataset discovery.

Metadata changes must not invalidate pixel or tile caches. Catalog revision and image pixel
revision remain separate.

### Bulk patch endpoint

Add a typed endpoint such as:

```text
PATCH /v1/datasets/metadata
```

```rust
pub struct BulkImageMetadataPatchRequest {
    pub dataset_ids: Vec<String>,
    pub operation: ImageMetadataPatchOperation,
    pub expected_revisions: BTreeMap<String, String>,
}

pub enum ImageMetadataPatchOperation {
    Set { key: String, property: ImageMetadataProperty },
    Remove { key: String },
}
```

Use protocol types from `newvolim-protocol`; do not hand-author separate Rust and JavaScript wire
shapes. The server validates dataset IDs through the existing registry, validates property keys and
types once, then uses Blockflow's per-image lock and revision-checked atomic replacement.

A bulk edit spans separate Zarr stores and therefore cannot be one filesystem transaction. Return
one typed result per dataset (`updated`, `unchanged`, `conflict`, `readOnly`, or `error`) and never
roll back successful independent images. Limit request size and process writes with bounded
parallelism. Duplicate dataset IDs are rejected. The authorization rule is the same as single-image
editing.

The patch reads the latest document while holding the image lock, changes only the named property,
and preserves all other properties and unknown Zarr attributes. A missing expected revision is not
accepted from the interactive UI; this prevents overwriting another user's edit. Unchanged writes
remain no-ops.

## State and correctness rules

1. Dataset ID is the identity for selection; path labels are presentation only.
2. The Zarr image metadata document is authoritative; catalog records are disposable.
3. A catalog row carries the exact document revision from which its properties came.
4. Every mutation is revision checked and changes only the requested property or full document.
5. UI updates a row only from the server's successful result, never from an assumed optimistic
   write.
6. Directory expansion, filters, sorting, and visible columns cannot change selected dataset IDs.
7. 2D/3D dimensionality is irrelevant to metadata resolution.
8. Metadata failures are per dataset and cannot make the entire catalog disappear.

## Implementation sequence

### Phase 1: correctness and protocol

- Add the dimension-neutral Blockflow image-group resolver.
- Move all ROZT metadata paths off `OmeVolumePyramid::open` when no volume is needed.
- Verify metadata GET/PUT for `2079_R1` and one 3D image.
- Add shared catalog and bulk-patch protocol types.

### Phase 2: catalog index and API

- Hydrate dataset entries with cached metadata snapshots and key summaries using bounded parallel
  reads.
- Add refresh behavior and update the cache after writes.
- Implement revision-checked bulk set/remove with per-dataset results.

### Phase 3: tree table and search

- Refactor the file browser to a tree table with stable checkbox selection.
- Add name/path search, metadata filter chips, visible counts, and select-visible.
- Add persistent metadata column selection and typed cell formatting.

### Phase 4: bulk and single editors

- Add the bulk dialog and result summary.
- Refactor to one page-level single-image editor.
- Expose descriptions, reload on open, show writability, and handle revision conflicts by offering
  a reload rather than silently replacing data.

## Focused verification

Avoid a broad test campaign. The implementation needs these targeted checks:

1. 2D `[y,x]` and 3D `[z,y,x]` image groups resolve to the correct metadata owner.
2. Bulk set changes only the chosen key across mixed v2/v3 images and reports a read-only target.
3. A stale expected revision returns a conflict while preserving the external edit.
4. Presence, absence, and typed equality filters return the expected dataset IDs.
5. Selection survives folder collapse and filtering; select-visible selects only matching images.
6. A successful edit updates the visible cell and search result without rescanning pixels.

## Deliberately deferred

- Arbitrary Boolean filter expressions and numeric range queries.
- Editing NGFF standard fields such as axes or channel definitions from this table.
- A persistent central SQL metadata database.
- Cross-store all-or-nothing transactions.
- Copying image metadata into every object-table row.

