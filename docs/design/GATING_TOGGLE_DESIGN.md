# Toggleable segmentations, gating, and pane layouts

Status: implemented and audited on 2026-09-30. Saved named gates remain an optional future
extension; every required review, gating, layout, export, and trash behavior below is present.

## Implementation record

- `FeatureManifest.segmentations` exposes first-class label/table pairings. Explicit
  `segmentation_result` metadata takes precedence over the same-name import fallback.
- Stable object identities stay `u64` through CSV import, the binary object cache, review state,
  inspection, label matching, and JSON responses.
- Durable review state is stored as a Zarr v3 overlay with
  sorted `uint64` IDs and boolean `toggled` and `deleted` arrays. Mutations use optimistic review
  revisions, an OS file lock, fsynced atomic replacement, and interrupted-swap recovery. The
  server defaults to the user state directory, so source datasets may be read-only; tests and
  embedders can retain dataset-local overlays. Source columns provide defaults and sparse review
  entries override them in either direction.
- Object markers and label masks share server-side All, Toggled, and Gated filtering. Context
  menus provide Include, Exclude, Delete, Centre, and measurement inspection. Individual deletion
  has immediate restore, and one gate application can be undone.
- Labels without an object table use a sparse label-ID review overlay and support include,
  exclude, delete, restore, and included-only rendering without enumerating the whole mask.
- Histogram and scatter plots evaluate the full non-deleted table. Scatter responses combine a
  deterministic representative sample with a full-population density grid. Range, rectangle, and
  polygon gates are exact; short-lived gate tokens prevent applying a stale evaluation.
- The five specified layouts are implemented as pane presets. Gate and line-profile panes replace
  fixed overlays where specified, split ratios are draggable and browser-persisted, and dataset
  focus, selection, caches, and time point remain session-wide.
- The split tree is the mounted pane model. The browser aborts superseded gate-plot requests and
  polls lightweight review revisions so edits made by another client invalidate only that result.
- `newvolim-protocol` owns strict camel-case query structs shared by Axum and the wasm client;
  unknown query fields are rejected. Native `ngff-object-table` Zarr tables and explicit
  identity metadata are preferred, with CSV and Parquet compatibility retained.
- CSV export supports all, toggled, gated, and deleted populations with result, review revision,
  population, and gate provenance. Whole segmentation results move paired label, table, and review
  groups to a dataset-local trash and can be restored.

Focused verification: server feature-store tests, 15 UI tests, protocol contract tests, wasm32 check,
release server build, and release Trunk build pass. A live four-object audit verified camel-case
viewport filtering, exact item lookup, delete/restore, HTTP 409 for a stale gate token, atomic gate
application and undo, provenance export, durable review arrays, and whole-result trash/restore.
Headless Chromium mounted the rebuilt WebAssembly UI and displayed the recursive 40-dataset tree.
The broader legacy suites still require external Palace/image fixtures that are absent on this
host; their fixture failures are outside this feature.

## Goals

ROZT should support reviewing a segmentation as a population of objects rather than only as a
colored image layer. A user must be able to:

- toggle an individual segmented object on or off without losing it;
- show all objects, only toggled objects, or only objects in the current gate;
- delete an individual segmentation object, with an immediate undo path;
- gate objects from a one-dimensional histogram or a two-dimensional scatter plot;
- replace the toggled population with the current gate;
- click a scatter point and centre the image views on that object;
- remove an entire segmentation result from its layer menu; and
- open the gate editor in a standard split layout without making the viewer layout specific to
  gating.

This builds on the useful part of Toggle-Untoggle: exclusion is reversible, excluded objects keep
their identity and position, and accepted and excluded populations can both be exported. ROZT's
model is more general because the inclusion state applies to any segmentation joined to an object
table and can be set by gates as well as clicks. See [Grishchenko et al., 2025](https://journals.biologists.com/jcs/article/138/22/jcs264154/369870/Toggle-Untoggle-a-cell-segmentation-tool-with-an).

## Terms and semantics

The following states must remain separate:

| State | Persistence | Meaning |
| --- | --- | --- |
| `toggled` | Durable | The object is accepted and included. `true` means active. |
| `gated` | Temporary until a gate is saved | The object satisfies the current gate expression. |
| `deleted` | Durable tombstone | The object has been removed from this segmentation result. |
| `selected` | UI only | The one object currently selected or inspected. |
| layer visibility | UI only | The entire layer is currently drawn. |

`toggled=true` is deliberately defined as included. The word “toggled” is otherwise easy to read
as either “changed” or “switched off.” UI text should use **Included** and **Excluded** where space
allows, while storage and APIs use the requested `toggled` name.

If a source has no `toggled` column or review overlay, every non-deleted object is treated as
`toggled=true`. Existing datasets therefore retain their current appearance.

Deleting and toggling are different operations. Toggling preserves an object for later review and
export. Deleting creates a tombstone, removes it from all display modes and normal exports, and is
undoable until the review state is compacted. The original label image and source measurement table
are not rewritten for each click.

## A segmentation result

The UI needs one first-class `SegmentationResult`, even though its data currently arrives as
separate label and object layers:

```text
SegmentationResult
  id                    stable dataset-local name
  labels                optional labels/* image
  objects               object/measurement table
  identity_column       stable object ID, normally label_id
  label_identity        labels pixel value maps to identity_column
  review_state          toggled/deleted state and revision
```

Gating requires an object table with a stable identity column and at least one numeric property.
Image navigation also requires centroid coordinates. A labels-only layer can still support
right-click toggle/delete by label ID, but it cannot offer measurement gates until a table is
joined.

The association should eventually be explicit in NGFF metadata. Name guessing remains an import
fallback:

```json
{
  "segmentation_result": {
    "version": 1,
    "labels": "../../labels/cellpose-dapi",
    "objects": "../../tables/cellpose-dapi",
    "identity": "label_id",
    "label_value": "label_id"
  }
}
```

## Logical table columns and persistence

The logical object table exposes these Boolean columns:

| Column | Missing default | Role |
| --- | ---: | --- |
| `toggled` | `true` | accepted/included object |
| `deleted` | `false` | deletion tombstone |

For the native object table described in `docs/design/NEWFORMAT.md`, producers may write
`columns/toggled` directly. It should be a compressed Boolean or bit-packed array aligned with the
other columns. A missing array is a virtual all-true column and consumes no disk space.

Interactive review must also work with CSV, Parquet, read-only tables, and producer-owned native
tables. ROZT should therefore persist edits in a small review overlay keyed by stable object ID:

```text
tables/cellpose-dapi/
  ... source table ...
  reviews/
    default/
      zarr.json
      ids/               uint64, sorted
      toggled/           bool
      deleted/           bool
      revision           uint64 metadata value
```

Only values that differ from the source/default need entries. The server merges the overlay with
the source into the logical `toggled` and `deleted` columns. This avoids rewriting a 500,000-row
CSV or a label pyramid after every click and preserves edits if the spatial table is reordered.

An export or materialization command can later write a dense `columns/toggled` array. The review
overlay remains the authoritative interactive edit log until that operation succeeds atomically.

The first version has one named review, `default`. The layout permits named reviews later without
changing object identity or gate formats.

## Interaction in the image view

### Display modes

Each segmentation card gets a compact **Show** selector:

- **All**: show every non-deleted object;
- **Toggled**: show only non-deleted objects with `toggled=true`;
- **Gated**: show only non-deleted objects satisfying the current gate.

The default is **All**, matching current behavior. When a gate exists, objects in the gate are also
highlighted with an outline in All or Toggled mode. This makes a gate visible before the user hides
the rest of the population.

The card header shows concise counts such as `41,137 total · 18,204 toggled · 2,316 gated`.

### Context menu

Right-clicking a label mask or object marker selects its stable ID and opens the same menu:

- **Exclude** when `toggled=true`;
- **Include** when `toggled=false`;
- **Delete object**;
- **Centre in views**;
- **Inspect measurements**.

After deletion, a toast offers **Undo**. A deleted object is no longer hit-testable through the
normal overlay, so restoration also remains available from a short “recently deleted” list in the
segmentation card.

The segmentation card's `…` menu contains **Delete segmentation result**. This is a different,
layer-level operation. It requires a confirmation that names the labels group, object table, and
review overlay that will be moved to a dataset-local trash area. Physical removal from trash is a
separate maintenance action.

### Rendering consequences

Object markers are filtered against `deleted`, the selected display mode, and the current gate.
Label tiles apply the same membership test while converting label IDs to RGBA. Label ID zero stays
transparent. This keeps mask and centroid representations consistent.

The server should keep two dense in-memory bitsets per open result, indexed by the table's internal
row: toggled and deleted. At 500,000 rows, each bitset is about 61 KiB. A label-ID-to-row lookup
connects label pixels to the bitsets. Dense label IDs can use an array; sparse IDs use a hash map.
The review revision participates in label tile cache keys.

## Gate editor

The gate editor operates on one segmentation result at a time. Its header contains the result
name, population counts, and the display mode. The first version supports one or more gates joined
by AND. The internal representation can support richer Boolean expressions later.

### One-dimensional histogram

1. Choose a numeric column.
2. The server returns a histogram and the count represented by each bin.
3. Drag a lower and upper threshold over the histogram.
4. The gated count and image highlight update after a short debounce.

The range is inclusive at both ends. Missing and non-finite values fail the gate. The plot shows a
separate missing-value count instead of silently placing those rows in a bin.

### Two-dimensional scatter plot

1. Choose numeric X and Y columns.
2. Draw a rectangle or polygon gate.
3. Drag vertices to refine a polygon; Escape cancels the current edit.
4. The server evaluates the gate against the full table and reports the exact count.

The browser need not receive every point. Up to 50,000 deterministic representative points are
returned for interaction, together with a density grid for the full population. Each interactive
point carries its stable object ID. Gate membership is always evaluated on the server against all
rows, so sampling changes plot appearance but never the gated population.

Clicking a point fetches or uses its centroid, sets the shared image focus to `[x, y, z]`, selects
the object, and centres every applicable slice view. Double-click can additionally switch the main
image pane to XY for a 2D result. The camera zoom is preserved.

### Applying a gate

The primary action is **Set toggled = gate**. It atomically sets:

```text
toggled = true   for non-deleted objects satisfying the gate
toggled = false  for non-deleted objects outside the gate
```

This replacement behavior is necessary because a new dataset defaults to all objects toggled. An
action that only turned gated objects on would otherwise do nothing. The button displays the
resulting count and requires confirmation when it will change many rows. One Undo operation restores
the previous bitset.

Secondary actions can be added without changing the model:

- **Include gated**: turn matching objects on and leave the rest unchanged;
- **Exclude gated**: turn matching objects off and leave the rest unchanged;
- **Invert gate**.

Gates can initially live in the browser session. A later **Save gate** action can store the gate
definition by name; applying a gate always persists only the resulting toggled state.

### Gate representation

```json
{
  "version": 1,
  "result": "cellpose-dapi",
  "all": [
    {"range": {"column": "dapi_mean", "min": 18.0, "max": 91.5}},
    {
      "polygon": {
        "x": "area_um2",
        "y": "dapi_mean",
        "vertices": [[20.0, 15.0], [75.0, 20.0], [68.0, 90.0], [25.0, 82.0]]
      }
    }
  ]
}
```

Columns are addressed by stable column keys rather than display labels or numeric positions. Gate
evaluation uses the source precision. Plot coordinates may be float32.

## Server API

The exact route spelling can follow existing conventions, but the operations should have these
boundaries:

```text
GET  /objects/{result}/review
     -> revision and total/toggled/deleted counts

PATCH /objects/{result}/review
      {expectedRevision, ids, operation: include|exclude|delete|restore}
      -> new revision and counts

POST /objects/{result}/gate/plot
     {plot: histogram|scatter, columns, bins, currentGate}
     -> bins or sampled points, density grid, exact counts

POST /objects/{result}/gate/evaluate
     {gate}
     -> exact matching count and a short-lived gate token

POST /objects/{result}/review/from-gate
     {expectedRevision, gateToken, operation: replace|include|exclude}
     -> new revision and counts

GET  /objects/{result}/items/{id}
     -> centroid, measurements, toggled, deleted
```

Gate tokens avoid returning or resending hundreds of thousands of IDs. They bind the gate to a
result revision and expire quickly. Applying a stale token returns a conflict and asks the client
to evaluate again.

The browser response remains separate from the on-disk format, as described in `docs/design/NEWFORMAT.md`.
Histogram bins, scatter samples, density grids and viewport objects should use compact binary
columnar responses once behavior is stable. JSON is acceptable for an initial implementation.

Writes use an `expectedRevision`. A conflict never overwrites another user's changes silently.
The current server has no user identities, so the default review is shared by all connected users.
Named per-user reviews require authentication and are outside this first design.

## General pane layout model

Gating should use a general pane system rather than a special overlay on the 3D pane.

```text
PaneLayout = Leaf(PaneId, PaneContent)
           | Split(Axis, ratio, first, second)

Axis        = Horizontal | Vertical
PaneContent = Slice(XY|XZ|YZ) | Volume3D | GateEditor | LineProfile | Empty
```

A split tree expresses the requested layouts:

```text
2 × 2:  Horizontal(Vertical(A, B), Vertical(C, D))
1 × 2:  Horizontal(A, B)
2 × 1:  Vertical(A, B)
single: A
```

The implementation should expose presets before allowing arbitrary splitting:

| Preset | Intended contents |
| --- | --- |
| Volume review | XY, XZ, YZ, 3D |
| Volume + gate | XY, XZ, YZ, Gate; replaces 3D by default |
| 2D review | one large XY pane |
| 2D + gate | 1×2 with XY and Gate |
| 2D + profile | 2×1 with XY and Line profile |

Opening the gate editor chooses **Volume + gate** for 3D data and **2D + gate** for 2D data. Closing
it restores the previous preset. A pane's `…` menu can later change its content, split it, or close
it. Split ratios should be draggable and stored per browser.

Image panes share dataset focus, selected object, time point and layer state. Each slice pane keeps
its own zoom. Analysis panes consume selection and focus but do not own a second copy of them.

This model also removes the need for the line-profile panel to float over annotations. It can remain
floating during the transition and later become a normal `LineProfile` pane.

## Performance plan

- Load toggled and deleted state into compact bitsets when the result is opened.
- Apply viewport, toggle, deletion and gate filters before encoding object responses.
- Cache numeric table columns used by an open gate; a float32 column with 500,000 rows is about
  2 MiB.
- Compute exact one-dimensional histograms in one column scan.
- Compute exact polygon membership in a two-column scan using bounding-box rejection followed by a
  point-in-polygon test.
- Debounce gate edits by roughly 80–120 ms and cancel stale evaluations.
- Return deterministic scatter samples so points do not jump between small gate edits.
- Return a density grid when the population exceeds the interactive point budget.
- Invalidate only the affected segmentation overlay and label tile revision after a review edit;
  image tiles and unrelated layers remain valid.
- Batch context-menu edits and gate applications through the same review transaction path.

For the current Teresa tables, a full two-column scan is small enough to start with. Spatial
indices remain responsible for image viewport queries; gating indices should be added only after
measurements show that column scans are limiting interaction.

## Failure and safety behavior

- A missing toggled column means all objects are included; it is not an error.
- A segmentation without stable IDs is read-only for review until imported with identities.
- A gate referring to a removed or non-numeric column is shown as invalid and is not applied.
- Non-finite values never match numeric gates.
- Deleting a segmentation result moves its groups to trash atomically; partial deletion is not
  exposed as success.
- Applying a gate and updating toggled state is one atomic review revision.
- Exports declare whether they contain all, toggled, gated or deleted objects.
- Undo stores the previous sparse changes or bitset until the dataset/session undo budget is
  exceeded; compaction is explicit.

## Implementation sequence

### 1. Review state and direct manipulation

1. Introduce `SegmentationResult` discovery and explicit label/table association.
2. Add the logical `toggled` and `deleted` columns with missing defaults.
3. Implement the review overlay, revision checks and batch mutation API.
4. Add right-click Include, Exclude, Delete and Centre actions.
5. Add All, Toggled and Gated display modes; Gated is disabled until a gate exists.
6. Apply the same state to object markers, label tiles, inspection and exports.

Acceptance: a legacy segmentation opens unchanged; excluding an object survives reload; toggled-only
mode hides it in both marker and mask rendering; restoring it brings it back; deletion can be undone.

### 2. Gate editor

1. Add exact histogram queries and a draggable range gate.
2. Add scatter samples, density grids, rectangle/polygon editing and exact evaluation.
3. Highlight the gate in image views and enable Gated display mode.
4. Implement **Set toggled = gate** as an atomic, undoable operation.
5. Centre views when an interactive scatter point is clicked.

Acceptance: gate counts are exact against an independent table scan; sampled scatter rendering does
not affect membership; applying a gate persists the expected toggled IDs.

### 3. Pane layouts

1. Replace `ViewMode`'s fixed grid/single distinction with pane content plus a split tree.
2. Implement the five presets above and movable split dividers.
3. Open Gate in the former 3D slot for a volume and beside XY for a 2D image.
4. Move line profile into a pane after gating is stable.

Acceptance: focus and selection stay synchronized while switching presets; pane changes do not
restart dataset loading or discard image caches.

### 4. Export, trash, and polish

1. Export all/toggled/gated/deleted populations with explicit provenance.
2. Add the segmentation-result trash and restore workflow.
3. Add saved named gates if users need repeatable gating definitions.
4. Profile gate evaluation and add column summaries or indices only where measured.

## Decisions made by this proposal

- `toggled=true` means included.
- Missing toggle state defaults to true.
- The current gate and durable toggled state are independent.
- **Set toggled = gate** replaces the toggled population rather than merely turning matches on.
- Individual deletion is a tombstone; it does not rewrite source labels immediately.
- Whole-result deletion goes through trash.
- Gate membership is exact on the server even when scatter display is sampled.
- Gating opens as a pane and uses the 3D slot by default for volume data.
- The first UI exposes standard layouts backed by a more general split-tree model.
