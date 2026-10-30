# Orthogonal view parity refactoring plan

Status: implemented

Date: 2026-10-12

## Implementation record

Completed on 2026-10-12. The implementation uses the shared protocol types `Axis3`,
`OrthogonalPlane`, `PlaneFrame`, and `PerPlane<T>` throughout the browser, portable renderer, scene
conversion, and server. The generic intensity, label, staged-label-preview, and profile endpoints
all carry a plane and level-zero cut. The former XY tile endpoints remain thin compatibility
adapters for older clients; the conflicting XY profile route was retired after all callers moved.

Image and label pyramid choice, progressive tiles, retained frames, object queries and counts,
label hover, profiles, drawing tools, and SAM prompts now use the selected plane's frame. Object
query results and bounds are stored per plane. Model revisions declare their supported interactive
planes, and both browser and server enforce that capability. Z propagation remains an explicit
SAM2 video capability rather than a general restriction on side-plane prompting.

ROZT vector files now identify schema version 2 and record each shape's owning orthogonal plane;
legacy and QuPath files decode as XY. Plane-local storage preserves GeoJSON holes and metadata,
while conversion to renderer geometry produces canonical physical XYZ through `PlaneFrame` and
the NGFF transform. Shapes can be created and edited in every owning plane. Other panes display a
read-only geometric cross-section, including an annotation's declared cut-axis extent. Keeping the
editable representation plane-local is deliberate: it preserves exact GeoJSON round trips and
avoids an ambiguous inverse projection during vertex edits.

The remaining direct XY references are defaults, two dimensional source capability checks,
legacy endpoint and format adapters, the XY population-series viewport, or the model-specific Z
propagation path. They no longer select a separate `OrthoPane` rendering implementation.

## Objective

Treat XY, XZ, and YZ as three instances of the same orthogonal-view system. A plane may differ in
axis mapping, voxel spacing, extent, and model or asset capabilities. It must not differ because
the UI, route, cache, or tool was written specifically for XY.

This refactoring covers image rendering, progressive tiles, labels, objects, annotations, line
profiles, hover and selection, SAM work areas, pointer interaction, loading state, and cache keys.
The 3D volume pane remains a separate view type.

## What the code does today

The server-rendered intensity slices are already mostly symmetric. `FrameRequest.slice_axis` and
the portable orthogonal renderer can render all three planes, and `OrthoPane(plane)` already uses
the plane's horizontal and vertical axes for basic placement, scale bars, crosshair movement, pan,
and zoom.

The remaining XY preference is structural rather than cosmetic:

| Concern | Current behavior | Consequence |
| --- | --- | --- |
| Plane vocabulary | The UI has `Plane`; the protocol separately has `SamPlane`; several places use `[2, 1, 0][pane_index]` | Axis rules and conversions can disagree |
| Progressive intensity tiles | `/tiles/xy/...`, `portable_xy_tile_png`, and `visible_tiles` only handle a 2D XY image at Z=0 | XZ and YZ wait for complete server frames and cannot use the same progressive cache |
| Label rendering | Label tiles are requested and drawn only when `plane == Plane::Xy` | Side panes omit segmentation labels |
| Label inspection | Pointer hover and clearing are enabled only in XY | An ID cannot be inspected from XZ or YZ |
| Vector annotations | The editor stores QuPath XY geometry plus a Z plane and filters the overlay to XY | Drawing, selecting, and editing do not work equivalently in XZ or YZ |
| Pointer tools | Non-XY panes are forced into pan for most tools | Tool behavior depends on plane identity |
| Line profiles | State, route, sampler, and overlay use XY endpoints and a Z value | Profiles cannot be acquired in the side panes |
| Object overlays | Projection is mostly generic, but loading and displayed-count bookkeeping contain XY branches | Status and refresh behavior can depend on which pane happened to run |
| SAM | Work areas have a plane, but legacy fields are named `z`, `bounds` are described as XY, and some accept/propagation paths distinguish XY | Plane-aware UI sits on a partly XY-shaped contract |
| Pane state | Images use named `xy/xz/yz` fields while zooms and DOM nodes use positional arrays | It is easy to update one representation and forget another |

Some XY-specific code is valid and should remain behind an explicit capability boundary:

- A dataset whose Z extent is one is a two dimensional dataset. XZ, YZ, and volume panes may be
  hidden for that dataset.
- QuPath GeoJSON is an XY image-plane interchange format. Its importer and exporter may remain
  XY-specific adapters.
- A model can support only selected input planes. The model descriptor should say so and the UI
  should disable unsupported operations with an explanation.
- Older stored SAM work areas and annotations need backward-compatible decoding.

## Target model

### One shared plane type

Move the orthogonal plane enum into `newvolim-protocol` (or a smaller common crate if protocol
dependencies become undesirable) and use it in every crate:

```rust
enum Axis3 { X, Y, Z }

enum OrthogonalPlane { Xy, Xz, Yz }

struct PlaneFrame {
    plane: OrthogonalPlane,
    horizontal: Axis3,
    vertical: Axis3,
    cut: Axis3,
}
```

`PlaneFrame` is derived from the enum rather than serialized. It owns all coordinate operations:

- horizontal, vertical, and cut axes;
- stable pane index, label, and route token;
- plane extent and physical spacing from XYZ metadata;
- `[u, v] + cut -> [x, y, z]` and the inverse;
- level-zero to pyramid-level coordinate conversion;
- viewport bounds, tile bounds, and crosshair cut index.

Call plane-local coordinates `u` and `v`. Reserve `x`, `y`, and `z` for canonical dataset
coordinates. Remove local axis tables and conversions once callers use these methods.

### State keyed by plane

Replace parallel named fields and magic array indices with a small fixed `PerPlane<T>` container:

```rust
struct PerPlane<T> {
    xy: T,
    xz: T,
    yz: T,
}
```

It provides `get(plane)`, `get_mut(plane)`, and iteration over `(plane, value)`. Each plane owns:

- current and previous image tiles;
- current and previous label tiles;
- tile transition and pending URL set;
- request generation, loading/error state, and last complete frame;
- viewport zoom and DOM reference.

The linked crosshair and canonical XYZ focus remain dataset-wide. Panning a pane changes the two
focus components in its `PlaneFrame`; selecting a cut changes the third. A pane request or tile
completion may update only that pane's state.

### Capability-driven behavior

Introduce a small capability description for each source and operation:

```rust
struct PlaneCapabilities {
    visible_planes: EnumSet<OrthogonalPlane>,
    editable_planes: EnumSet<OrthogonalPlane>,
}
```

The actual Rust representation need not be `EnumSet`. Dataset dimensionality, label dimensionality,
object-table coordinates, annotation interchange format, and model descriptors populate these
capabilities. Components ask whether an operation is supported; they do not compare against XY.

Examples:

- a `[y, x]` label source exposes XY only;
- a `[z, y, x]` label source exposes all orthogonal planes;
- an object table without Z can be shown in XY and may expose an explicit `z = 0` projection in
  side panes, but it must not pretend to contain measured Z positions;
- a SAM revision that supports XY only exposes `interactive_planes = {XY}`.

## Generic data paths

### Intensity tiles

Replace the XY route with a plane route:

```text
GET /v1/datasets/{dataset}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}
```

`cut` is a level-zero voxel index. The sampler maps it to the selected pyramid level through
`PlaneFrame`; this avoids callers mixing source-level and level-zero coordinates. Channel windows,
timepoint, render generation, and other pixel-affecting values remain query inputs and cache-key
inputs.

Generalize `portable_xy_tile_png` to `portable_plane_tile_png`. Its chunk planner constructs XYZ
coordinates through `PlaneFrame`, uses the existing session chunk cache, and returns source-aligned
tiles for any plane. Use the same level selection rule for all planes: projected source resolution,
physical spacing, device pixels, and current pane zoom determine the level.

The UI then uses the existing progressive strategy in every visible orthogonal pane: immediately
reproject the last complete image, keep the previous complete tile set until the replacement set is
ready, and replace tiles progressively without substituting a coarser level after a finer level has
been displayed. Hidden panes do not request tiles.

Keep the old `/tiles/xy/...` endpoint temporarily as an adapter to `plane=xy, cut=0`, then remove it
after stored clients and tests have moved.

### Label tiles and ID inspection

Use the same plane tile contract for labels:

```text
GET /v1/datasets/{dataset}/labels/{label}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}
```

Generalize label chunk planning, level choice, transform, old-tile retention, opacity, outlines,
selection, gates, and toggled-only filtering. Black label value zero remains transparent in every
plane.

Keep value inspection in canonical coordinates. Pointer movement maps `[u, v, cut]` through
`PlaneFrame` and sends one XYZ coordinate to the value endpoint. Debounce and generation checks
are per pane so a late XY result cannot overwrite a newer XZ hover result. The status bar includes
the source layer, ID, plane, and canonical XYZ coordinate.

### Objects and measurement tables

Make one projection function produce plane-local points from canonical XYZ positions. Bounds
queries use the current plane's cut axis and slab. Move object load ownership out of the XY pane so
three mounted panes cannot race to replace one global result; use either a union of visible pane
bounds or one per-plane query/cache entry.

Displayed and total counts are recorded per object layer and plane. A table without Z follows its
declared capability rather than an XY conditional.

### Line profiles

Change profile state and wire types to include `plane`, plane-local endpoints, and a level-zero cut
coordinate. Generalize the endpoint and sampler:

```text
GET /v1/datasets/{dataset}/profile/{plane}
    ?level=...&u0=...&v0=...&u1=...&v1=...&cut=...&channels=...
```

The response identifies its plane and returns canonical XYZ for each sample, distance in
level-zero voxel units, and physical distance computed with the horizontal and vertical axis
spacings. The profile overlay is drawn in its originating pane. Refreshing channels or contrast
retains that plane. Normalization remains a plot presentation option and does not alter sampled
values.

### Vector annotations

Do not extend QuPath's `z` field to mean three different cut axes. Make ROZT's native annotation
representation canonical and three dimensional. Build on `newvolim_scene::AnnotationGeometry`,
whose coordinates are already physical XYZ, and extend it as needed to retain polygon holes,
multipolygons, timepoint, class/style metadata, and planar extent.

Drawing maps plane-local pointer points into physical XYZ with `PlaneFrame` and voxel spacing.
Rectangle and ellipse basis vectors lie along the selected plane's two physical axes. Hit testing
and drag edits map the canonical geometry back into that pane. A legacy annotation layer is decoded
as XY at its stored Z plane. QuPath import/export remains an adapter with a clear refusal or
flattening choice for geometry that QuPath cannot represent.

Rendering semantics must be explicit:

- in the annotation's owning plane, show the complete shape when the current cut intersects its
  declared thickness;
- in another orthogonal plane, show the geometric intersection with the current slice rather than
  flattening the whole shape onto it;
- points and lines use a configurable physical slab tolerance;
- selection and edit handles appear only where the represented geometry can be edited without an
  ambiguous projection.

Store a schema version and migrate existing native layers as XY. Keep disk migration and QuPath
conversion at the storage boundary; the pane component should see only the canonical type.

### SAM and other segmentation models

Retain the existing plane-aware work-area behavior, but replace `SamPlane` with the shared plane
type. For a versioned wire migration:

- rename work-area `z` to `cut` while accepting `z` as a legacy alias;
- document `bounds` as plane-local `[u0, v0, u1, v1]`;
- store prompts and correction strokes in plane-local coordinates together with the plane and cut;
- derive model crops through the generic plane crop function;
- express propagation as movement along the work area's cut axis, even if a particular model only
  supports Z propagation;
- put supported interactive and propagation planes in the model capability descriptor.

Accepting a mask writes canonical XYZ provenance plus its dense label result. The UI shows tools
in every supported plane and gives a capability message in unsupported planes. There is no global
"SAM means XY" fallback.

## UI and interaction rules

`OrthoPane` should contain no feature checks of the form `plane == XY`. It receives a plane and
builds the same layer stack in this order for all three instances:

1. retained prior intensity frame;
2. current progressive intensity tiles;
3. retained and current label tiles;
4. object canvas;
5. vector annotations and line profile;
6. SAM work area, prompts, preview, and brush cursor;
7. crosshair, scale bar, loading/error indicator, and hover status.

Pointer dispatch depends on tool behavior:

- navigation tools and ordinary click-drag pan in any plane;
- drawing tools capture the pointer and create plane-local input in any supported plane;
- select, hover, context menu, and delete use the same path in every plane;
- temporary pan works in every tool and plane;
- cursor choice depends on the active action, not on the plane.

The view ribbon can still offer XY, XZ, YZ, grid, and volume layouts. Choosing a single plane
changes layout only; it must not switch to a different rendering or editing implementation.

## Implementation sequence

### Phase 1: establish the shared coordinate contract

1. Add `Axis3`, `OrthogonalPlane`, `PlaneFrame`, and `PerPlane<T>`.
2. Replace UI `Plane`, protocol `SamPlane`, pane-index matches, and cut-axis array literals.
3. Add serde compatibility for existing SAM values and stored state.
4. Make capture, loading, and error state per plane without changing rendered behavior.

This phase is deliberately mechanical. It creates one compiler-checked vocabulary before changing
network and storage behavior.

### Phase 2: unify image rendering and progressive caching

1. Generalize source-level selection, visible bounds, tile planning, URL generation, and transforms.
2. Add the plane tile server endpoint and portable sampler.
3. Enable tiles for all visible planes and all Z extents.
4. Retire named `Slices { xy, xz, yz }` access in favor of `PerPlane`.
5. Keep socket-rendered planes as a fallback until tiled rendering has completed successfully.

This phase should land before annotation work because every later overlay can then use one stable
viewport transform.

### Phase 3: unify labels and objects

1. Generalize label routes and tile planning.
2. Make label hover and selection use canonical XYZ picking.
3. Make object loading and counts per plane or based on a deliberate union query.
4. Remove overlay and status mutations owned specifically by the XY pane.

### Phase 4: unify tools and profiles

1. Replace plane branches in pointer down, move, up, double-click, leave, cursor, and context-menu
   handlers with tool capabilities.
2. Add the generic line-profile request and response.
3. Store profile plane and render it in that pane.
4. Verify physical lengths with anisotropic spacing.

### Phase 5: migrate native annotations

1. Define and version the canonical spatial annotation schema.
2. Add legacy XY decoding and QuPath adapters.
3. Move drawing, hit testing, selection, editing, undo, and display to canonical geometry.
4. Implement cross-plane intersection display.
5. Remove direct QuPath geometry use from `OrthoPane` and session editing state.

### Phase 6: finish segmentation parity

1. Migrate work-area fields and all prompt/correction coordinate helpers.
2. Route crops and previews through the generic plane renderer.
3. Apply model plane capabilities in the toolbar and server validation.
4. Generalize propagation terminology and indexing while preserving model-specific limits.

### Phase 7: remove compatibility paths

1. Remove old XY tile/profile endpoints after their callers and fixtures have moved.
2. Remove `portable_xy_*` wrappers from generic viewer code; retain narrowly named regression tools
   only where they intentionally test XY.
3. Search for direct `Plane::Xy` comparisons. Each remaining occurrence must be in a 2D metadata
   decision, legacy adapter, format adapter, or explicit model capability test.
4. Update the README and protocol documentation.

## Verification strategy

Testing should focus on coordinate contracts rather than duplicating every UI action three times.

### Axis-permutation fixture

Create one small volume with unequal dimensions and spacings, for example shape `13 x 9 x 5` and
spacing `0.3 x 0.7 x 2.0`. Give each voxel a value derived from all three coordinates and include:

- an asymmetric label object with a known ID;
- several XYZ object centroids;
- one rectangle, polygon, line, and point in each orthogonal plane;
- expected line-profile values and physical lengths.

Permute the volume axes and plane selection. Rendering, picking, profile samples, tile bounds, and
annotation transforms must permute to the same result. These metamorphic tests catch swapped axes,
wrong cut coordinates, wrong pyramid scaling, and accidental cubic-voxel assumptions with much
less test code than three unrelated golden suites.

### Focused contract tests

- `PlaneFrame` round trips every `[u, v, cut]` coordinate and maps shapes/spacings correctly.
- Tile and label cache keys differ by dataset, timepoint, plane, cut, level, channel transfer, and
  generation.
- A stale result for one plane cannot replace another plane's image, labels, hover ID, or loading
  state.
- Level selection uses the displayed axes and physical device size in all planes.
- Legacy SAM work areas and legacy annotations decode as XY without changing their coordinates.
- Unsupported plane operations are rejected by the server even if a client bypasses the UI.

### Browser acceptance pass

On the asymmetric fixture and one real anisotropic volume, verify:

- pan, zoom, crosshair, progressive refinement, retained old image, and scale bar in every plane;
- labels, opacity, outlines, selected ID, hover status, and toggled/gated filtering in every
  supported plane;
- object positions, slab behavior, and counts;
- drawing, selecting, editing, deleting, undo, and context menus for annotations;
- line-profile plot, normalization, pixel length, and physical length;
- SAM area, prompts, preview, correction, and acceptance in every plane supported by the selected
  model;
- switching layouts does not reset plane state or cause another plane's late response to appear.

Run the focused Rust tests and one browser acceptance pass per phase. A broad test campaign is not
needed before the refactoring is visible and reviewable.

## Completion criteria

The refactoring is complete when:

1. `OrthoPane` builds the same layers and event handlers for XY, XZ, and YZ.
2. All plane-sensitive requests carry the shared typed plane and a level-zero cut coordinate.
3. Image and label tiles progressively render in every visible plane and use plane-complete cache
   keys.
4. Profiles, labels, objects, vector annotations, and supported SAM operations work from every
   plane.
5. Anisotropic axis-permutation tests pass.
6. Direct XY checks remain only at documented capability and compatibility boundaries.
7. True two dimensional datasets still present the compact XY-only layout based on their metadata.

## Main risks

- **Annotation migration:** QuPath geometry cannot represent arbitrary 3D planar geometry. Keep its
  adapter separate and never silently discard an axis during export.
- **Cache aliasing:** adding planes without cut and plane in every cache key can show plausible but
  incorrect tiles. Centralize key construction and test it directly.
- **Memory growth:** three progressive tile stacks can triple browser memory. Request visible panes
  only, bound each plane cache, and use one shared decoded server chunk cache.
- **Anisotropic coordinates:** voxel and physical coordinates are both necessary. Name them in
  types and convert only through `PlaneFrame` plus `LayerTransform`.
- **Out-of-order responses:** independent pane requests require independent generations and
  cancellation. A dataset-global generation alone is insufficient.
- **Partial migration:** maintaining separate old and new paths inside `OrthoPane` would preserve
  the original problem. Compatibility belongs in route and storage adapters, below the generic UI.
