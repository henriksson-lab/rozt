# Viewing Time-Lapse Tracking and Lineage in ROZT: Plan

Goal: ROZT should view the output of Blockflow's
`plate-timelapse-tracking` example (see `TRACKING_PLAN.md` and
`examples/plate-timelapse-tracking/README.md` in the Blockflow repo). That
means:

- per-frame labels and detections;
- cell identity across frames;
- lineage (divisions, merges, gaps);
- measurements over time;

all for multiwell plates of 2-D time-lapse images, with a design that also
works for time + 3-D.

First target dataset: `/husky/henriksson/tecan-img/ROW1_KIN_30min_Calcium_assay_Aftab_20250226.ome.zarr`.
It is an HCS plate with 12 wells, each `[t=10, c=3, z=1, y=2052, x=2456]`.
Tracking results are in
`/husky/henriksson/tecan-img/ROW1_KIN_30min_Calcium_assay_Aftab_20250226.tracking/`.

## What the tracker writes (the input contract)

Per field (series), under a result root that also holds `labels/`, `tables/`
and `tracking/`:

| path | content |
|---|---|
| `labels/<layer>/` | `uint64` detection ids, axes `t[,z],y,x` (the image's axes with `c` dropped), multiscale; only space is downsampled |
| `labels/<layer>-tracks/` | the same pixels relabelled by `track_id` (optional) |
| `tables/<layer>/` | native object table, one row per detection. Identity `detection_id`; coordinates `t[,z],y,x` (native level-0 voxels); `spatial_index.downsample = [false, true, true]`; columns `track_id`, `t_index`, `elapsed_seconds`, `area_*`, shape, `segment_*`, `measure_*` |
| `tables/<layer>-tracks/` | one row per maximal unbranched track. Identity `track_id`; coordinates `start_t,[start_z,]start_y,start_x`; `t_start`, `t_end`, `first_id`, `last_id`, `n_detections`, `n_parents`, `parent_track_id` (first parent only), `n_children`, `start_reason`, `end_reason`, border flags |
| `tables/<layer>-links/` | one row per graph edge. Identity `link_id`; coordinates `from_t,[from_z,]from_y,from_x`; `from_id`, `to_id`, `dt`, `elapsed_seconds`, `cost`, `kind` (0 continue, 1 divide, 2 merge, 3 gap) |
| `tracking/<layer>/tracking-summary.json` | counts, events, linker and capabilities, parameters, `drift_offsets_physical` per frame, code tables |
| `tracking/<layer>/graph.json` | napari parent map `{child_track: [parent_tracks]}` |

Identities and invariants:

- **Detection ids are unique within a series.** `detection_id = t_index·Z·Y·X
  + local`; label pixels hold the same id.
- **`track_id` is the first detection id of the track.**
- **Lineage:** a track's parents are the tracks whose last detection links to
  its first detection. A track with two parents follows a merge; a track with
  two children ends in a division or split.
- **Coordinates in tables are native pixels, not drift-corrected.** Overlays
  therefore line up with the image as stored.

## Decisions

- **D1. Time is the session timepoint.** Everything time-dependent follows the
  existing `timepoint` signal (`newvolim-ui/src/app.rs:655`,
  `newvolim-portable` `Session::set_timepoint`): label tiles, object queries,
  selection, trails and plots. There is no second time cursor.
- **D2. A table's role is declared, never guessed from column names.** A table
  is `detections`, `tracks` or `links` only if its metadata says so (item 5).
  Without the declaration, tables stay plain object tables, as today.
- **D3. Results may live apart from the image** (item 3). Writing into the
  source plate stays supported but is not required.
- **D4. Lineage computation lives on the server.** The UI asks for a subtree,
  a trail or a time series, and never loads whole link tables. The
  `FeatureStore` already holds tables in memory (`feature_store.rs:3232`). A
  field has about 25k detections, so lineage indexes built at load time are
  cheap. Plate-wide views come from the collection index, not by loading every
  field.

## Phase 1: per-frame results shown correctly (items 1–3)

### 1. Label overlays follow the timepoint

Today `read_label_region` (`newvolim-server/src/feature_store.rs:2984`) fixes
every axis other than `x`, `y` and `z` at index 0. `LabelLayer` keeps `axes`
but no time extent, and `label_tile` (`feature_store.rs:1991`), the tile and
value routes, and `label_tile_url` / `label_value_url`
(`newvolim-ui/src/api.rs:675`) carry `z` only.

Changes:

- `LabelLayer` records the index of `t` and its extent (per level, but `t` must
  be equal across levels; refuse otherwise). `shape_xyz` stays spatial.
- `read_label_region(.., z, t)`: select `t` on the time axis, clamped to its
  extent. A label without `t` ignores it.
- Routes `labels/{label}/tiles/xy/...` and `labels/{label}/value` take
  `t=<u32>`, defaulting to 0, so old clients are unchanged. Tile cache keys
  include `t`.
- UI: `label_tile_url` and `label_value_url` take the timepoint. Label tiles
  re-request on a timepoint change, like image tiles do.
- If the label's `t` extent differs from the image's, show a card warning and
  clamp.

Tests:

- Server: a `[t, y, x]` label with distinct ids per frame returns frame `k`'s
  ids for `t=k`.
- Label value lookup honours `t`.
- A label without `t` is unchanged.

### 2. Object tables follow the timepoint

Today `read_native_object_table` (`feature_store.rs:3232`) reads only `x`, `y`
and `z` coordinates, so all frames are drawn together. `ObjectGrid` is
spatial only. The objects queries (`/objects/{name}`, `objects-3d`), gate
plots, review and export see every row.

Changes:

- `ObjectTable` gains `times: Option<Vec<u32>>`, read from the spatial-index
  coordinate whose axis is `t` (ngff-object-table) or from a `t`/`t_index`
  column for CSV/Parquet tables.
- Frame lookup: `rows_by_t: Vec<Range>`. Tables are sorted by tile and `t` is
  the first index axis with a tile of one, so a frame is usually one contiguous
  run; otherwise keep one `ObjectGrid` per frame. Build lazily.
- `ObjectsQuery` and the `objects-3d` query take `t: Option<u32>`. When the
  table has times and `t` is given, return only that frame. Time-filtered
  results are cached per `(table, t)`.
- Gating, review, export and row inspection have a scope: **current frame**
  (default for a timed table) or **all frames**. This is item 11's switch, but
  the plumbing (an optional time filter on every row-set operation) belongs
  here.
- UI: object layers re-query on a timepoint change. Layer cards show "frame t
  of T".

Tests:

- A table with three frames returns only frame `t` rows.
- `objects-3d` filters the same way.
- A table without `t` is unchanged.
- The decimation sample is stable within a frame.

### 3. Results stored apart from the image ("overlay datasets")

Today discovery (`newvolim-server/src/main.rs:4317`, `declares_multiscales`)
registers only groups that declare multiscales. `FeatureStore::discover`
(`feature_store.rs:2705`) finds `labels/` and `tables/` only under that image
group. Separate job outputs are full copies of the input (`job_store.rs`,
around line 2462). A tracking result directory without the image is
invisible.

Changes:

- **Overlay dataset.** A Zarr group with an `overlay` attribute, for example
  `{"overlay": {"version": 1, "source": "<relative or absolute path to the
  image group>"}}`, together with `labels/`, `tables/` and `tracking/`. It is
  discovered as a dataset whose pixels come from `source` and whose features
  come from its own root. The source must resolve inside an allowed root;
  otherwise refuse with the reason.
- **Dataset model.** One image root (pixels, channels, transforms) plus one or
  more feature roots, merged in `FeatureStore::dataset`. Label and table names
  collide only within one root; across roots, prefix with the overlay name.
- **Opening an image.** A plain image dataset lists the overlays that point at
  it ("tracking results: cells"), so either entry reaches the same view.
- **Writing.** Review edits, trash and sidecars on overlay features are written
  under the overlay root, never the source.
- **Blockflow side.** The tracker writes the `overlay` attribute into each
  per-series result root (`--output` mode): `source` relative when possible,
  otherwise absolute. In-place mode needs nothing.

Tests:

- An overlay pointing at a fixture image shows the image with the overlay's
  labels and tables.
- A missing or out-of-root source is refused with a message.
- An edit lands in the overlay root.

### 4. Plate navigation (nice to have)

Discovery already finds every field image. Add a plate view:

- **Recognise HCS plates.** Read `ome.plate` and each well's `well.images`.
  Show a well grid (rows × columns) with per-well status from the tracking
  collection index (`tracking/<layer>-index.json`): field count, tracks,
  detections.
- **Open from the grid.** Clicking a well opens its field, or the field's
  tracking overlay when one exists.
- **Keep shared settings.** Moving to another well keeps channels, contrast,
  layer settings and timepoint (same axes are expected; refuse to carry over
  otherwise).

Tests: a two-well HCS fixture lists both wells in order and opens each field.

## Phase 2: knowing what a tracking table is (items 5–6)

### 5. Table roles and the link between the three tables

Done together with Blockflow, in `ngff-object-table` (shared crate):

- Add an optional, namespaced extension field to `TableSpec`,
  `extensions: {name: value}`, round-tripped verbatim. This is the "provenance
  extension" Blockflow's plan already lists as missing.
- The tracker writes `extensions["tracking"]`:
  - on the detections table:
    `{"version": 1, "role": "detections", "track_column": "track_id",
     "time_column": "t_index", "elapsed_column": "elapsed_seconds",
     "tracks": "../<layer>-tracks", "links": "../<layer>-links",
     "summary": "../../tracking/<layer>/tracking-summary.json",
     "label": "../../labels/<layer>", "track_label": "../../labels/<layer>-tracks"}`;
  - on the tracks table: `{"version": 1, "role": "tracks", "detections":
    "../<layer>"}`;
  - on the links table: `{"version": 1, "role": "links", "detections":
    "../<layer>", "kind_codes": {"0": "continue", "1": "divide", "2": "merge",
    "3": "gap"}}`.
- ROZT reads the role:
  - `tracks` and `links` tables are **not** listed as object overlays. They
    feed the lineage index (item 7) and the lineage panel (item 9);
  - a `detections` table becomes a "tracked objects" layer whose card offers
    trails, the lineage panel and time plots.
- Legacy outputs without the extension: optionally recognise them by
  `tracking/<layer>/tracking-summary.json` next to the tables. Only that exact
  file counts, never column-name guessing (D2).

Tests:

- Extension round trip in `ngff-object-table`.
- Role-tagged tables are hidden from the overlay list and appear in the
  tracking card.
- An untagged table with a `track_id` column stays a plain overlay.

### 6. Colouring by identity

Today column colouring maps values onto viridis (`measurement_color`), which
is meaningless for an id.

Changes:

- **Categorical colouring.** A colour mode for integer columns hashes each
  value with `hashed_color` (`feature_store.rs`, as label layers already do).
  It is the default for identity-like columns declared by item 5
  (`track_column`, `detection_id`, `parent_track_id`).
- **Matching colours.** Markers coloured by `track_id` use exactly the same
  colour as `labels/<layer>-tracks` pixels for that id, so the two views
  agree.
- **Lineage colour mode (optional).** Daughters inherit a hue from the root
  ancestor and vary in lightness by depth. This needs the lineage index from
  item 7.

Tests: hashed colour equality between a label pixel id and a marker of the
same `track_id`.

## Phase 3: lineage views (items 7–11)

### 7. Selection that follows a track

New server structure: a **lineage index**, built when a detections table with
a tracking role is loaded, from the detections, tracks and links tables. It
holds:

- `detection → (row, t, track)`;
- per track: `detections` ordered by time, `parents`, `children` and link
  kinds, taken from the links table so merges keep every parent.

Endpoints, under `/v1/datasets/{d}/tracking/{table}/`:

- `track/{track_id}`: the track's detections (`id`, `t`, position, row),
  parents and children with link kinds, start and end reasons.
- `lineage/{track_id}?up=<n>&down=<n>`: the connected subtree: ancestors up
  to `n` generations, descendants down to `n`. Defaults: whole component,
  capped at 2,000 tracks.
- `at/{t}/{detection_id}`: resolve a clicked detection (or label pixel id) to
  its track.

UI:

- **Pick a cell.** Clicking a detection marker or a label pixel selects its
  **track**, not the row. The selection survives timepoint changes: frame `t`
  highlights that track's detection at `t`, or shows "not present at t".
- **Highlight.** The existing label isolation and selection outline,
  generalised from one id to the set of the track's ids, applied per frame.
- **Step along the track.** Keyboard: `[` / `]` move to the previous or next
  frame in which the track exists; `Shift+[` / `Shift+]` move to its parent
  or child. At a division, cycle through the children.
- **Selection scope.** Track only, track plus ancestors, track plus
  descendants, or whole lineage.

Tests:

- Index construction on a fixture with a division, a merge and a gap.
- Endpoint payloads.
- Selection persists across `set_timepoint`.

### 8. Track trails

A read-only overlay per tracked-objects layer, drawn in 2-D and in the 3-D
splat path:

- **What is drawn.** For each visible track, a polyline through its
  detections from `t - back` to `t + forward` (defaults 5 and 0, adjustable).
  Segments fade with temporal distance. Branches are drawn at divisions and
  merges, dashed for gap links. Colours come from item 6.
- **What is fetched.** One request per (table, `t`, window, bounds):
  `trails?t=&back=&forward=&x0..` returns flat polyline buffers for tracks
  with a detection in view. It is decimated with the same deterministic id
  hash as markers when it exceeds a budget.
- **Selected track only.** An option draws only the selected lineage (item 7),
  over the whole movie.
- **Drift.** Tables hold native coordinates, so a trail jumps wherever the
  stage moved. A "remove stage drift" toggle subtracts
  `drift_offsets_physical` from the summary: all trail points go into the
  current frame's coordinates (`p - drift[t_point] + drift[t_current]`). The
  card shows when the summary lacks drift offsets.
- **Rendering.** Polylines join the annotation compositor as non-editable
  primitives, with a separate budget so they do not displace annotations
  (this is the 4,096-primitive issue in `docs/audits/HANDOVER.md`). Alternatively they get
  a dedicated CPU line splat like the markers. Decide after measuring with
  2,000 tracks × 6 points.

Tests:

- Trail endpoint geometry on a fixture, including the drift toggle and a
  branch.
- The decimation is stable while panning.

### 9. Lineage tree panel

A new pane kind ("Lineage"), available in the split layouts like the gate and
profile panes (`PanePreset`/`PaneLayout`, `newvolim-ui/src/app.rs:77,111`).

Layout:

- time runs horizontally, in frames or seconds when `elapsed_seconds` exists;
- each track is a horizontal bar from `t_start` to `t_end`, placed by a
  standard tidy-tree layout of the lineage;
- connectors are styled by link kind: divide is solid fork, merge solid join,
  gap dashed;
- start and end reasons are glyphs at the bar ends, for example unmatched,
  frame gap, border or last frame.

What it shows:

- **Default:** the selected lineage, from `lineage/{track}` (item 7).
- **Overview:** all lineages of the field with any branching, sorted by size,
  with a filter for minimum branches and for "contains split–merge bubble".
  The bubble filter is the view for inspecting segmentation flicker before
  any correction.

Interaction:

- Clicking a bar selects the track and jumps to the timepoint under the
  cursor.
- The current timepoint is a vertical line, and the selection is highlighted
  in both directions.
- Hovering shows the track's row (reasons, `n_detections`, parents and
  children).

Data note: `tracks.parent_track_id` stores only the first parent. The panel
uses the lineage index (links), which keeps every parent.

Tests:

- Layout determinism.
- A bubble (split then merge within k frames) renders as one fork and one
  join.
- Click → selection and timepoint.

### 10. Measurement over time

A new pane kind ("Time series"):

- **Plot.** A chosen numeric column of the detections table (default
  `measure_mean`) against time (`elapsed_seconds` if present, else
  `t_index`), for the selected track. Optionally also its ancestors and
  descendants, coloured by track, with breaks at divisions.
- **Overlay mode.** All tracks currently in view, or a gate's population, as
  thin lines plus a median or quantile band. Decimated by id hash past a
  budget.
- **Data.** `tracking/{table}/series?tracks=…&column=…` returns `(t, value)`
  pairs per track. `series?population=view|gate&column=…&t_range=…` returns
  aggregated bands.
- **Interaction.** Clicking a point jumps to that timepoint and selects that
  detection.
- **Time display.** Where tables provide `elapsed_seconds`, the time slider
  shows it.
- **Export.** The plotted series as CSV.

Tests:

- Series endpoint values against the table.
- Band quantiles on a fixture.
- The x axis falls back to `t_index`.

### 11. Gating and review across time

With item 2's time filter, every row-set operation has a scope:

- **Current frame:** gate plots, review edits and exports see frame `t` only.
  This is the default for timed tables.
- **All frames:** the whole table, as today.
- **Track-level:** gate on per-track summaries (for example the mean of
  `measure_mean` over the track, or response = value at `t_end` − value at
  `t_start`). These come from the lineage index, and the gate's population is
  a set of tracks whose detections are then highlighted in every frame.

Rules:

- **Gate scope.** A gate definition records its scope. A gate made in one
  scope is not applied in another without saying so on the card.
- **Review edits.** Include, exclude and trash apply per detection. A
  "propagate to whole track" action exists, and the review sidecar records
  which way the edit was made.

Tests:

- Scoped gate plots count the right rows.
- A track-level gate highlights the track in every frame.
- Propagation is recorded and undoable.

## Order and dependencies

1. **Phase 1 first:** items 1, 2 and 3 (and optionally 4). Without them even
   plain per-frame results look wrong.
2. **Item 5 next.** It is a small cross-repo change: `ngff-object-table`
   extension plus Blockflow writing the roles and the overlay attribute. Item 6
   needs item 5's declarations for its defaults.
3. **Item 7** (lineage index and selection). Items 8, 9, 10 and 11's
   track-level scope all build on it.
4. **Then 10, 9, 8, 11**, in the order that pays off soonest for the calcium
   assay: plots of green over time come before the tree view.

Each item lands with its tests and a `docs/audits/HANDOVER.md` entry, in the house style.

## Blockflow-side tasks implied by this plan

- Write `extensions["tracking"]` roles on the three tables (item 5), once
  `ngff-object-table` has the extension field.
- Write the `overlay` attribute in per-series result roots in `--output` mode
  (item 3).
- Optional: a `parent_track_ids` list column, or rely on the links table, which
  this plan does.
- No change needed for drift: per-frame offsets are already in
  `tracking-summary.json` (`tracking.drift_offsets_physical`).

## Open questions

- Overlay datasets (item 3): relative `source` paths resolve against the
  overlay root. Is an absolute path inside an allowed root acceptable for the
  Tecan layout (results directory next to the plate)?
- Should a plate view open the image or its tracking overlay by default when
  both exist?
- Trail rendering through the annotation compositor or a dedicated line splat
  (item 8)? Decide by measurement.
- For time + 3-D: trails and the lineage panel are unchanged. Per-frame
  `objects-3d` and 3-D label slices follow from items 1 and 2. Is anything
  else needed?

## Implementation status (2026-10-04)

Items 1–11 are implemented and not committed. Server routes, the UI and the
tests are described in `docs/audits/HANDOVER.md` (2026-10-04 entry). These were verified on
the Tecan ROW1 tracking output, both through the server and through a
Playwright walkthrough of the UI:

- overlay and plate discovery;
- per-frame labels and objects;
- track selection and stepping;
- the lineage tree with bubbles;
- the time series and population band;
- trails.

Known gaps, not done:

- Review edits made through "include/exclude whole track" do not record
  provenance in the tracking sidecar.
- There is no optional "colour by lineage root" mode. Colour by track
  (`hashed_color`) is the default for detections.
- Start and end reasons on lineage bars appear only as tooltips, not as glyphs.

Done since (2026-10-04, second pass):

- 3-D trails. They can be turned on and off from the ribbon's Tracking tab, and
  travel with the 3-D marker request as `ObjectOverlayRequest.trails`.
- The floating toolbar became a ribbon above the panes, with View, Annotate,
  SAM and Tracking tabs. It no longer covers side panes, so the 96 px padding
  hack is gone.
- The Y axis slider is docked beside the panes instead of floating over them.

Done since (2026-10-12):

- Trails are drawn in the XZ and YZ panes too, each pane loading its own.
- Missed frames inside a track are drawn as a dashed gap connector, in 2D and
  3D.
- Divisions and merges are marked where they happen: amber diamonds and
  magenta squares in 2D, dots of the same colours in 3D.


## Optional measured features on lineage bars (design, 2026-10-28)

Status: version-1 implementation deployed and browser-verified on 2026-10-28.
Contract and usage are documented in `docs/feature-tables-v1.md`. The design
below records the intended behaviour; see that contract for the supported subset.
Cross-domain typed properties, including track, lineage, division and link
subjects, are designed in `docs/plans/PROPERTY_SYSTEM_PLAN.md`. That plan deliberately
keeps measured feature columns distinct from sparse editable assertions while
sharing schemas, predicates and presentation components.

### User requirements

- Any feature actually measured for the relevant cells should be selectable on
  the tree; fluorescence is the first use case, not a special data path.
- Request measurements explicitly. Per-cell Phase intensity should not be
  computed merely because Phase was the segmentation input. Basic geometry
  required by tracking remains available. Existing Phase features in this
  dataset need not be removed.
- Unrequested features are absent from the plotting picker, not disabled/N/A
  options. Missing observations within an existing, computed feature are a
  separate situation and must not become numeric zero.
- Keep the current viewport-height layout: table and tree scroll internally.

### Current foundations and gaps

Blockflow's `src/ops/measure.rs` already provides
`Measurements::for_labels` with multiple typed `IntensityImage` requests;
`IntensitySet::standard()` includes count/finite count, sum, mean and extrema.
The plate tracking example demonstrates measuring an existing label plane
against a supplied intensity image. Its `FrameRow` and detection publisher
currently expose a fixed segmentation-intensity and one measurement-channel
schema. The CellProfiler Human benchmark's normalized luminance is a
benchmark convention, not the right default for raw fluorescence integration.

ROZT's `FeatureStore::tracking_series` already produces per-track points for
one numeric detection-table column, including detection IDs, time and nullable
values. `LineagePanel` currently paints each track with a constant ID colour.
The feature-table import path is separate from tracking-series column lookup;
there is no general feature-table-to-detection join in that lookup yet.
`ObjectColumn` also currently lacks units, feature roles and provenance.

For this pilot, `measure_sum`/`measure_mean` in the imported native detection
rows are Phase statistics. Green/Red QC values are separate CSVs for 20 of
108 frames, not complete measurement traces. They must not be mistaken for
continuous fluorescent measurements or silently replaced with zeros.

### Measurement contract

Use one producer-neutral feature-table contract for both a small channel
measurement job and optional richer Blockflow/CellProfiler-like workflows.
Bind each table to a particular object set, detection identity domain and mask
revision. Use stable detection IDs within their series/domain, never row
position or track ID as the per-frame join key. Preserve integer IDs exactly.
Reject duplicates and incompatible object revisions; left-join missing
measurements as null without dropping detections.

Store measured columns with stable feature references (table/run plus column),
display labels, value types, units, source channel/region, statistic and
producer/configuration provenance. Native columnar or typed Parquet tables
can carry the values; discovery must identify them as feature tables rather
than introducing duplicate spatial object layers. Legacy columns in a
tracking detection table remain valid feature sources.

Do not put required intensity summaries into the core geometry contract or
fill unwanted mandatory legacy intensity fields with fake zeros. Make the
intensity bundle and published feature schema depend on the requested plan.
Tracking still receives the geometry it actually needs. Existing readers
remain compatible with already published `segment_*` and `measure_*` fields.

For the simple preset, keep the Phase-derived labels and tracking fixed and
request Green/Red integration for every timepoint. Record raw sum, mean and
pixel/finite count (plus extrema if requested). Raw total is sum(I); mean is
sum(I)/valid pixel count. Total depends on cell size, so retain area and make
the statistic explicit. Background correction is a separate requested
measurement with a named method; never apply display normalization, brightness,
opacity or per-frame contrast to quantitative inputs.

Source bindings refer to the actual image group and channel, not merely a
colour or GUI visibility. Phase and fluorescence can be sibling groups with
different dtypes. Check time correspondence, lattice and composed spatial
transforms; require explicit registration/resampling if they differ.

A richer workflow may publish morphology, texture or classifier features by
the same contract. If it segments different objects, those IDs do not become
cell IDs automatically: it must supply an explicit relationship/aggregation
to the tracked cells or remain a distinct object set.

Re-linking tracks without changing detections should reuse these measurements.
Changing masks requires invalidating/recomputing the affected measurements.

### Tree display

Keep the existing track extent, label, connectors and selection outline. Add
one narrow time-varying band per chosen feature inside each track rectangle.
For Green and Red, two labelled bands are clearer than a mixed RGB fill. The
feature picker contains only published features bound to this object set;
optional Phase appears only if actually produced. Feature choice is not a
request to launch a measurement pipeline.

Use one shared display range per feature across the compared tracks and
lineages, with a legend and optional display-only log scaling. Do not
independently normalize each track. Show raw values and units in the tooltip.
At a missing observation, draw a gap/hatch; measured zero remains a real
value. Do not invent a continuous curve through missing scans, propagate a
mother's measurement into daughters, or replace a whole track with one mean.
Clicking a time bin selects that detection/time using the existing shared
XY/3D selection. An optional track-level summary is constant along a bar and
must be identified as such. Categorical features can use discrete bands.

Adding bands increases row height inside the bounded tree scroller, not the
page height. Start with two bands and allow choosing other produced features.
The separate time-series panel can show detailed curves for the same feature
references. Preserve track-ID colours as an outline/identity cue rather than
confusing them with the quantitative colour scale.

### Implementation order

1. Add a configurable measurement-only preset on existing labels and explicit
   channel bindings; publish complete per-frame feature tables. Generate full
   27-frame B2 Green/Red measurements as the first integration example.
2. Add feature-table binding/discovery and a common column resolver in ROZT.
   Expose only produced features, with units/types/provenance. Resolve values
   by detection ID and cache by feature and object revisions.
3. Extend the existing series machinery with a batched feature request for
   the selected track/lineage. Project only requested columns; avoid image
   rereads and avoid one request per tree bar or measurement. Retain existing
   single-column URLs for compatibility.
4. Add tree-band selectors, a shared range legend and time-bin hover/click
   behaviour. Reuse the same feature references in time-series views. Cull
   off-screen rows if large lineages make SVG cell counts excessive.

Acceptance checks: unrequested Phase creates neither a computed column nor
an option; sum and mean distinguish size changes; zero differs from missing;
nonfinite/missing pixels retain counts; duplicate/reused IDs across incompatible
mask revisions cannot join; re-linking does not invalidate unchanged detection
measurements; gaps/divisions stay explicit; a non-fluorescence feature works
without special renderer code; large tables/bands do not cause page scrolling.
