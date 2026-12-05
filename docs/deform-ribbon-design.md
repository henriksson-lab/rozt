# Deform ribbon: multi-knot editing, rigid+knot transforms, 3D knots (design, 2026-11-23)

Status: agreed direction with the user; not implemented. Builds on `docs/design/BSPLINE_TRANSFORM_LAYERS.md`
(bspline_displacement_v1 layers) and `docs/bspline-sampling-notes.md` (clamping, ray box).

ROZT is general-purpose: nothing here assumes slabs, pancreas, two layers, a cut plane, axis
names or units. Everything works for any image layer that carries a displacement field, in any
pane orientation, for any dataset unit.

## Goals (user requests)

1. A dedicated **Deform** ribbon tab, next to View / Annotate / Landmarks / ..., instead of buttons in
   the layer card.
2. **Select several knots** (rectangle, add or toggle, all, none, invert).
3. Move a selection with a **crosshair gizmo** (drag = translate). Add **rotate** options, so a whole
   tissue (layer) or a section of it can be rotated.
4. **Add or remove points**: grid **refine** (exact) and **coarsen**, including refining only a
   selected region.
5. **Knots in z as well**: a 3D control grid with 3-component displacement.
6. Rigid placement and knots are combined, but the user can work **as if there were only knots**:
   the rigid part is handled automatically and can be hidden.

## Transform model

Per displaced layer: `world <- Placement (rigid: rotation + translation) <- pull-back field D`.
Content shown at world point w is the source at `s = P^-1 w + D(P^-1 w)` (existing convention,
layer-physical units).

* The **rigid placement** carries whole-layer rotation and translation exactly, at any angle.
* The **field** carries everything local. D is a sum over grid levels (hierarchical B-spline,
  see Grid below): `D = sum_l D_l`.
* **Unified editing ("knots only" view).** Knots are drawn at their world positions, i.e. where
  their tissue is currently displayed, after both P and D. Every tool acts on those positions.
  An edit is routed automatically:
  * if the selection is the whole layer (all knots, or the "Whole layer" toggle), translation and
    rotation go into P. Exact, no folding limit, and D is unchanged in the layer frame;
  * otherwise it goes into D for the selected knots, with the unselected knots held fixed.
  With **Hide rigid** on (default), P is not shown as a separate control; the user only sees knots
  moving and rotating. A "Routing" readout (rigid / knots) and a menu item "Bake rigid into knots"
  (only possible for small angles) or "Extract rigid from knots" (least-squares rigid fit of D,
  moved into P) keep the two in sync on request.
* **Clamping** (see sampling notes) applies to D only. Rotating a *section* through knots is
  therefore limited (local Jacobian entries <= L_ENTRY, i.e. roughly <= 10-15 degrees over a few
  knot spacings, less at the boundary to fixed knots). At the limit the gizmo stops, and the ribbon
  shows "clamped". Whole-layer rotation via P is unlimited.

## Selection

* Select mode (ribbon toggle, or hold a modifier): rectangle drag on empty space selects knots
  whose displayed position is inside it. Shift adds, Ctrl toggles, Esc clears. Ribbon buttons:
  All, None, Invert, Grow/Shrink by one knot.
* Works in every 2D pane whose axes are field axes (XY for 2D fields; XY, XZ and YZ for 3D
  fields). With a 3D field, a rectangle in XY selects the knots of the current z-slab of the grid
  (the nearest knot layer, optionally "all z": a ribbon toggle).
* Selected knots are highlighted; the count is shown in the ribbon.

## Gizmo (crosshair)

* Shown at the selection centroid (pivot), in every pane where the selection is visible.
* Drag the centre: translate in the pane plane. Drag the ring or arm handle: rotate about the
  pivot in the pane plane (about the pane normal). Alt-drag the centre: move the pivot only.
* Ribbon numeric fields: dx, dy, dz (dataset units), angle about the pane normal, and an
  optional 3D rotation (axis plus angle) for the whole-layer route. Snap step settings.
* During a drag the 2D panes update every pointer move (existing optimistic path). The server
  3D view updates on release (existing).

## Solving knot coefficients for a multi-knot edit

Targets are the new world positions of the selected knots (translated or rotated); unselected
knots keep their current displayed positions. The coefficients of the selected knots (and only
those) are solved by least squares so that each knot's tissue lands on its target, using the
same pull-back relation as the single-knot solve. This is a small sparse linear system (D is
linear in the coefficients; the displayed-position inverse is solved by fixed-point iteration
as now, iterated with the solve). Then the clamp is applied. Undo stores whole-grid snapshots,
as now.

## Grid: refine and coarsen, region refinement, z knots ("add or remove points")

* **Refine x2 (exact).** Halving the spacing of a uniform cubic B-spline represents the same field
  exactly (subdivision mask [1, 4, 6, 4, 1] / 8 and [4, 4] / 8 per axis). This adds points without
  changing the shape.
* **Coarsen x2.** Least-squares fit onto the coarser grid, then clamp. The ribbon shows the
  approximation error (max |delta D|) before the user confirms.
* **Refine region.** Adds a finer level covering the selection's bounding box (hierarchical,
  `D = coarse + fine_local`), initialised to zero, so the shape is unchanged. Levels are listed in
  the ribbon. A level can be removed (with a confirmation if it is non-zero) or merged down
  (coarsen it into its parent).
* **Extend or crop** the grid extent (margins in knots).
* **Add z knots.** Converts a field on axes (x, y) to (x, y, z) with nz knot layers: the existing
  2D grid is copied to every layer, which is exact (D does not depend on z), and dz = 0. From then
  on knots can be moved in z, and the XZ/YZ panes get handles.
* Spacing, grid shape, number of levels and max |D| are shown in the ribbon.

## Format

`bspline_displacement_v1` already has `axes` (default `["x","y"]`). Extend it compatibly:

* `axes` may be any 2 or 3 of the dataset's spatial axes; `components` equals the number of axes
  (D has one component per field axis); `coefficients` shape `[components, n_axis..]`.
* Optional `levels: [...]`: additional grids (own origin, spacing, shape, coefficients) summed with
  the base grid. Old readers that ignore `levels` see only the base grid, so writers set
  `formatVersion` (or `minReaderVersion`) to make that explicit and readers reject what they
  cannot render.
* The rigid part stays in the existing placement (`SavedImageInstance.placement`), not in the
  sidecar. "Download" offers the field alone, or field plus placement (one JSON with both).

## Rendering

* 2D browser: a 3D control texture (`RGBA32F` or `RGB32F`) per level. Evaluation is 64 texelFetch
  per level (or 8 hardware-filtered fetches, Sigg & Hadwiger, an optimisation step). Box planning
  uses a per-level |D| bound in all three axes.
* Palace: generalise `RayDisplacement` to 3 axes and multiple levels, and dilate the ray box by
  the 3-axis bound (the clamp work does this for 2 axes first).
* Clamping in 3D: every Jacobian entry <= L_ENTRY. ||J||_F <= 3 * L_ENTRY, so 0.25 still gives
  ||J|| < 1 (injective); consider 1/6 for a 0.5 margin. Per level, and for the sum
  conservatively.

## Ribbon layout (Deform tab)

| group | controls |
|---|---|
| Layer | target layer picker (displaced layers; "Add field" creates a zero field on a plain layer) |
| Select | Select mode, All, None, Invert, Grow, Shrink, "all z" toggle, count |
| Transform | Move, Rotate, pivot reset, dx/dy/dz/angle fields, Whole layer, Hide rigid, routing readout |
| Grid | Refine x2, Coarsen x2, Refine region, Levels list, Extend/Crop, Add z knots, spacing/shape readout |
| Display | Knots, Arrows, Grid lines, |D| tint, knot size |
| History | Undo, Redo, Reset to file, Zero, Download, Bake/Extract rigid |

The layer card keeps only a one-line summary (field present, grid, max |D|, clamped or exceeds)
and a link "Open Deform tab".

## Server/API

* `PUT .../layers/{layer}/deformation` accepts the extended format and clamps it (as planned).
  Placement changes use the existing placement path. One commit per gesture: field and placement
  are saved together atomically when a gesture changes both (new endpoint or a combined body).
* Durable saved records and `history.jsonl` include placement when it changed.
  `fetch_edits.py` exports both.

## Order of work

1. Clamping + ray-box dilation (in progress).
2. Deform ribbon skeleton: move the existing controls there (layer picker, Display, History).
3. Selection (rectangle, modifiers) + gizmo translate with the multi-knot solve, then rotate
   (knots route).
4. Rigid routing: whole-layer translate/rotate into the placement, Hide rigid, combined commit.
5. Grid: refine x2, coarsen x2, extend/crop.
6. 3D knots: format, Add z knots, 2D shader 3D texture, XZ/YZ handles, Palace 3-axis, 3D clamp.
7. Region refinement (levels).
Each step: unit tests + real-browser acceptance as in `docs/design/BSPLINE_TRANSFORM_LAYERS.md` (pixel oracle
against a numpy reference that also evaluates placement and levels, interaction latency, no
regressions for plain layers).

## Progress

### Step 2: ribbon skeleton (2026-11-23)

Works:
- A **Deform** ribbon tab (capability `ribbon.deform`, feature `ui-ribbon-deform`, on by default).
- **Layer** group: a picker over all image layers, with plain layers marked "(no field)". "Add
  field" gives a plain layer a zero field over its NGFF extent: x/y axes, about six knot
  intervals along the longer side, one spare knot outside each edge. Nothing is displaced until
  a knot moves.
- **Edit** group: the knot-edit toggle.
- **Display** group: Knots, Arrows, |D| tint, knot size.
- **History** group: Undo, Redo (new; 128 steps per layer, keyed by dataset and instance; a new
  edit clears Redo), Reset to file, Zero, Download JSON.
- **Field** readout: grid, spacing, max |c|, fold bound, clamped or exceeds.
- The layer card keeps a one-line summary and an "Open Deform tab" button.
- An explicitly picked target layer is used strictly: knots are shown only while it is visible.
- Fixed on the way: layer cards are rebuilt when layer ids, visibility or field presence change
  (a restored shared view renumbers ids; the card showed a stale visibility checkbox).

Evidence (release, `127.0.0.1:9877`, hardware ANGLE/Vulkan, DPR 1, 1600x985, private copy of the
15b/16b pair):
- `bspline_browser_acceptance.py --drag --drag-delta 5 -3 --expect-unclamped --edit-actions
  --interaction`, now driven through the ribbon:
  - initial oracle 0.09 / 0.44 / 0.20 % (controls 50.3 / 38.0 / 44.7 %);
  - drag unclamped (bound 0.148);
  - Undo, Zero, Reset to file, Undo, Undo, Redo, Redo: saved grid exact (0 um) at every step,
    and pixels match each expected grid;
  - interaction: submit p95 2.3 ms, input-to-present p95 20.3 ms, no uploads.
- `--ribbon-check`:
  - the picker lists both layers;
  - View tab, then the card's "Open Deform tab", reopens Deform;
  - knot size 2 doubles the handle width (6.0 to 12.0 px);
  - the Knots toggle hides and shows all 36 handles;
  - Add field on the plain reference saves a 7x9 zero grid (reason "add field") and shows 49
    knots with |D| = 0.
- UI unit tests: 179 passed; the only failure is the pre-existing facade-import test.

Known gaps:
- The Field readout can scroll off the right edge of the ribbon at about 1300 px.
- Grid lines (Display) are not drawn yet.
- Download offers the field only; field plus placement comes with step 4.

### Step 3: selection and gizmo (2026-11-23)

Works:
- **Select** group: the Select toggle (it also turns on Edit knots), All, None, Invert, Grow and
  Shrink (8-neighbourhood in knot index space), and a count.
- Rectangle drag selects knots by displayed position. A click selects one knot; Shift adds; Ctrl
  or Cmd toggles; Esc cancels a running gesture, else clears the selection.
- **Gizmo** at the selection centroid, drawn in panes whose axes are the field's axes:
  - dragging the centre translates the selection;
  - dragging the ring rotates it about the pivot;
  - Alt-dragging the centre moves the pivot; "Reset pivot" restores the centroid.
- **Transform** group: typed dx and dy (field units) and an angle in degrees (from the field's
  first axis towards its second), applied with Move and Rotate.
- **Solve:** the targets are the moved displayed positions of the selected knots.
  - The selected coefficients alone are solved so that each knot's tissue lands on its target:
    collocation `D(target_k) = knot_k - target_k`, sparse rows with at most 16 taps, conjugate
    gradients on the normal equations, and a 1e-9 ridge towards the current values.
  - Unselected coefficients do not change. Unselected knots next to the selection therefore move
    slightly, by the B-spline support overlap; the note's "unselected knots keep their current
    positions" holds for their coefficients, not exactly for their displayed positions.
  - **Fold limit:** a motion is feasible when every pair touching the selection is within the
    limit (or, for a loaded grid, no worse than before) and every target is reached. Targets
    further than about two knot spacings are outside the selected coefficients' support and
    cannot be reached.
  - The whole motion is scaled back by bisection on its fraction, so the selection stops rigidly
    at the limit; the ribbon shows "clamped at N% (fold limit)". One gesture is one undo step
    (reasons "move knots" and "rotate knots").

Evidence: `bspline_browser_acceptance.py --select-test`, same setup as step 2. Each motion starts
from the file grid (Undo in between):
- The rectangle selected exactly the 2x2 block (3,2) to (4,3). Shift-click added a fifth knot,
  Ctrl-click removed it, Esc cleared the selection.
- Gizmo translate of (8, -5) px moved the block rigidly by (765.8, -478.6) um (rigid error 0.0 um).
  Only the 4 selected coefficients changed; bound 0.167; not clamped. Panes vs saved grid
  0.11 / 0.00 / 0.85 %.
- Gizmo rotation of -6 deg on screen applied -5.83 deg about the pivot, rigid, "clamped at 96%",
  bound 0.25; panes 0.09 / 0.00 / 0.89 %.
- A 260 px drag stopped at 5% = 1138 um, rigid, "clamped at 5%", bound 0.25;
  panes 0.11 / 0.07 / 0.89 %.
- Typed Move dx = 100 moved exactly (100.000, 0.000) um; Undo restored the grid exactly.
- Unit tests (`plane_warp`):
  - multi-knot translate and rotate land every selected knot on its target (< 1e-6 um);
  - a one-knot motion equals the single-knot solve;
  - a large motion stops at the fold limit and stays rigid;
  - a motion beyond the coefficients' reach is limited rather than faked.

Known gaps:
- At about 1300 px the ribbon scrolls horizontally (Transform and later groups).
- No snap settings.
- Gizmo handles are drawn only in panes whose axes are the field's axes; XZ/YZ come with step 6.
- The knot-drag path (no Select mode) keeps the per-knot clamp of the sampling-notes step 1.

### Step 4: rigid routing (2026-11-23)

Works:
- **Routing.** A gizmo motion goes to the layer's rigid placement when it acts on every knot
  (Select All, or the new **Whole layer** toggle, which needs no selection) and the layer may be
  placed. The reference image is the fixed placement frame, so its motions always go to the
  knots. Otherwise the motion goes to the knots (step 3).
  - The ribbon shows "Routing: rigid (whole layer) / knots / none selected"; the gizmo is drawn
    blue on the rigid route.
- **Rigid route.** World translation, or rotation about the pane normal through the pivot as
  displayed (`RigidPlacement::then` and `rotate_about`, composed after the current canonical
  placement).
  - Exact at any angle, with no fold limit; the field is unchanged in the layer frame.
  - Typed dx, dy and angle on this route are world motions along the axes that carry the field's
    axes.
  - Live preview: placement mutations through the existing per-layer, coalescing scene-mutation
    queue.
- **Combined commit.** `PUT .../layers/{layer}/deformation` accepts an optional
  `placement: ImageInstancePlacementEdit`.
  - The server validates the placement first (same rules as the placement endpoint), applies
    the field (fold-limit admission), then the placement; if the placement still fails, the
    previous field is restored, so the commit is all or nothing.
  - A gesture saves one record. `LayerDeformationExport.placement` (the canonical placement) is
    now in live and saved records and in `history.jsonl`. `fetch_edits.py` writes it to the
    `rozt` block, and Download JSON's provenance includes it.
  - "Download + placement" writes `{"field": ..., "placement": ...}`.
- **Undo and Redo** keep (field, placement) snapshots. A step whose placement differs is
  committed with it.
- **Hide rigid** (on by default) hides the placement readout; turned off, the ribbon shows
  "placement t = (...), angle about (axis)".
- The pixel oracle now applies a layer placement (world to layer local, R^T (w - t)).

Evidence (same setup as steps 2-3), `bspline_browser_acceptance.py --rigid-test`:
- Select All gives "Routing: rigid (whole layer)" and the rigid gizmo.
- Gizmo translate of (20, 12) px: placement translation (1914.6, 1148.8, 0) um against
  (1903.1, 1141.9) expected from the pane camera; the field is unchanged (0 um); reason "move
  layer". Panes vs the oracle with that placement: 0.08 / 0.00 / 0.18 %.
- Gizmo rotation of -25 deg on screen: 24.94 deg about -z, unlimited; field unchanged; panes
  0.10 / 0.01 / 0.00 %.
- Undo gives the translated placement exactly, Undo again gives identity (panes as initially:
  0.04 / 0.44 / 0.20 %), and Redo gives the translated placement again. Each is one combined
  record with field and placement.
- "None" gives "Routing: none selected"; Whole layer gives "rigid". The readout is hidden by
  default and shows "placement t = (1914.6, 1148.8, 0.0), 0.00 deg about (0, 0, 1)" when Hide
  rigid is off.
- During the translate drag, tissue pixels in the XY pane stayed at 0.999-1.004 of their
  pre-drag count (no blanking), with 13 placement requests for 13 pointer samples. The record
  was saved 0.26 s after release; the panes settled 1.76 s after release (warp re-plan for the
  new placement).

Regressions, all passing on this build:
- `--select-test` (knot route): (765.8, -478.6) um, -5.83 deg "clamped at 96%", 1138 um
  "clamped at 5%", typed 100.000 um.
- `--drag --edit-actions --interaction`: all steps exact; input-to-present p95 19.2 ms.
- `--clamp-test`, `--ribbon-check`, and the exceeding-sidecar run.
- `bspline_3d_check.py`: x1 -11.71, x2 -23.10, y1 -11.75 px, unchanged.
- Unit tests: protocol 106 (new: combined edit and export stay compatible with old bodies);
  UI 182 passed plus the pre-existing facade failure.

Known gaps:
- Bake rigid into knots and Extract rigid from knots are not implemented. Extracting a rigid part
  from a B-spline field is only exact away from the grid boundary, where the grid represents
  affine maps; this needs a decision on how the boundary is treated.
- Rigid preview costs one server placement mutation per pointer sample, and the warped panes
  settle about 1.8 s after release; a client-side placement preview would make it immediate.
- Typed rigid rotation uses the world axis normal to the field's axes; it does not follow a
  placement that has already tilted the layer out of that plane.
- The 3D view follows the placement through the existing path; the 3D check used identity
  placement only.

#### Step 4 follow-up (user feedback, 2026-11-23)

- The rigid part is hidden. There are no Whole layer or Hide rigid toggles and no placement
  readout. Routing stays automatic: selecting every knot moves the whole layer (rigid
  placement), otherwise the selected knots move. A small "whole layer" / "selected knots" note
  says which.
- **Refit rigid** (History group) replaces Bake/Extract.
  - A 2D Procrustes (Kabsch) fit of the displayed mapping `x -> x + D(x)` at the knots, interior
    knots only (the outer ring is pulled to zero by the implicit zero knots outside the grid),
    gives `A = (R, t)`.
  - The placement becomes `P A_L^-1`, where `A_L` is A in the placement's corner convention.
  - The field becomes the residual `D'(x') = A^-1(x') + D(A^-1 x') - x'`, fitted onto the same
    grid by least squares over the image's extent and fold-clamped.
  - Outside the image the mapping may change, because the rigid motion is not cancelled there.
  - One undoable step, one combined commit (reason "refit rigid"). The field readout shows
    "refit rigid: max change X um", the largest change of the displayed mapping over the image.
- Evidence (`--field rigid_like_field.json --refit-test`; the field is 1.5 deg about the image
  centre plus (300, -200) um, max |c| 1034 um, bound 0.129):
  - placement 1.50 deg about -z with translation (-435.2, 195.0, 0) um;
  - residual max |c| 3.1 um;
  - displayed mapping over the image changed by at most 0.13 um (independent numpy check),
    reported 0.0 um;
  - panes vs the oracle with the new placement and field 0.10 / 0.00 / 0.00 %;
  - Undo restored the field (0 um) and the identity placement.
- `--rigid-test` still passes: routing "whole layer" with all knots selected; translate, 24.94
  deg rotate, Undo, Undo and Redo exact; no rigid controls present.

### Step 5: grid refine, coarsen, extend, crop (2026-11-23)

Works (**Grid** group; protocol `BSplineDisplacementV1::{refined, coarsened, extended, cropped,
max_difference}`):
- **Refine ×2** is exact.
  - Cubic subdivision `B3(t) = sum_k w_k B3(2t - k)`, `w = [1, 4, 6, 4, 1] / 8`.
  - The fine grid starts one coarse spacing earlier with `2n + 3` knots per axis, so it covers
    the whole support.
  - The fold bound cannot increase: fine neighbour differences over the half spacing are convex
    combinations of the coarse ones.
- **Extend** adds one zero knot per side (exact).
- **Crop** removes one knot per side.
- **Coarsen ×2** is a least-squares fit, separable on a tensor sample grid with 4 samples per
  spacing over both supports, then fold-clamped knot by knot.
- Coarsen and Crop are previewed as "max |delta D| = X um" with Apply / Cancel.
- Every grid change clears the knot selection (indices change), is one undo step, and is one
  commit ("refine x2", "coarsen x2", "extend grid", "crop grid").
- **Server:** a grid change of a field that already exceeds the fold limit is admitted when it
  does not raise the fold bound (refining a loaded grid is not refused).

Evidence (`--grid-test`, sidecar grid 8x6 at 8 mm; differences measured independently in numpy
on a dense grid over both supports):

| step | grid | max diff to previous | reported | panes XY / XZ / YZ |
|---|---|---|---|---|
| Refine ×2 | 19x15 at 4 mm | 0.0 um | (exact) | 0.12 / 0.30 / 0.99 % |
| Coarsen ×2 of that | 12x10 at 8 mm | 0.0 um | 0.00 um | 0.09 / 0.44 / 0.20 % |
| Extend | 14x12 | 0.0 um | (exact) | 0.09 / 0.44 / 0.20 % |
| Crop | 12x10 | 0.0 um | 0.00 um | 0.09 / 0.44 / 0.20 % |
| Coarsen ×2, Cancel | | nothing saved | 44.52 um | |
| Coarsen ×2, Apply | 9x8 at 16 mm | 44.52 um | 44.52 um | 0.11 / 0.00 / 0.89 % |
| Undo | 12x10 | 6e-11 um to the original | | |

Unit tests (protocol):
- refine is exact and keeps the fold bound;
- extend is exact, crop round-trips it and reports its error;
- coarsen of a refined field recovers it;
- grid changes of an exceeding grid are admitted only when not worse.

Known gaps:
- Coarsen after refine returns a larger grid than the original (12x10 instead of 8x6), because
  both operations keep the full support. Crop the zero margin if wanted.
- Refine's YZ pane mismatch (0.99 %) sits close to the 1 % oracle threshold: nearest-neighbour
  ties from float32 evaluation on the finer grid; the field is identical.
- Extend and Crop act on all sides by one knot; no per-side margins.

### Step 6: three-axis fields (2026-11-23)

Works:
- **Format.** `axes` has two or three entries, with one displacement component per axis.
  - `origin_um` and `spacing_um` follow `axes`; `shape` lists the last axis first (`[nz, ny, nx]`).
  - `ctrl_um` is `[component][(z)][y][x]`; existing two-axis documents are unchanged on the wire.
  - In ROZT, `BSplineDisplacementV1` stores a flat `ControlGrid`. `axis_indices()` stays
    two-axis-only (the in-plane tools use it and skip three-axis fields). The general methods
    are `field_axes`, `displacement3`, `control3`, `knot_position3`, `fold_safe_interval3`,
    `clamp_control_fold_safe3` and `interleaved_xyz_f32`.
  - Fold limit, admission, refine, coarsen, extend, crop and `max_difference` are n-D.
  - The fold limit is still 0.25 per entry. In 3D, `||J||_F <= 3 * 0.25 = 0.75 < 1`: injective,
    with less margin than in 2D (`1/6` would give 0.5).
- **Add z knots** (Grid group; generally "Add <missing axis> knots").
  - Copies the grid to every knot layer along the new axis, with about two intervals across the
    image (at least one voxel, at most the in-plane spacing) and a zero new component.
  - Exact wherever all four taps along the new axis fall in the grid, which covers the image by
    construction.
- **2D renderer.** Control grids are RGB32F 3D textures (two-axis fields have one layer). The
  shader takes 16 or 64 taps and adds every component on its own axis. Box planning grows boxes
  along every field axis.
  - The shader already sums up to four grid levels (units 1-4), ready for step 7.
- **Palace.** `RayDisplacement { physical_offset_xyz, unit_scale, levels }`; each
  `RayDisplacementLevel` has two or three axes and three interleaved components per knot. The
  ray box is dilated by the per-axis sum over levels.
- **Knots of three-axis fields** are shown in XY, XZ and YZ: each pane shows the knot layer
  nearest its cut along the pane normal, titled "knot (i, j, k)". A knot dragged in any pane is
  solved in 3D: its depth along the pane normal is kept, then it is fold-clamped in 3D.
- `bspline_v1.py` evaluates three-axis fields (`BSplineDisplacement(..., axes=("x","y","z"))`,
  `at_scene`, `add_axis`), and the pixel oracle applies every component on its own axis.

Evidence:
- `--volume-test`:
  - Add z knots gave axes xyz and a 6x8x5 grid, max difference to the two-axis field inside
    the image 8.5e-14 um; panes vs the oracle 0.06 / 0.30 / 0.99 %.
  - Knot handles: 27 in XY, 21 in XZ, 25 in YZ.
  - Dragging the XZ-pane knot (3, 2, 2) by (5, -3) px changed exactly that knot by
    (-575.3, 5.4, 342.5) um (z included), fold bound 0.236. Panes vs the oracle of the saved
    3D grid: 0.08 / 0.05 / 0.10 %. Undo was exact.
- `bspline_3d_check.py --three-axis` (every case as its three-axis form):
  - x1 -11.71, x2 -23.10, y1 -11.75 px, sidecar (+0.29, +0.17), origin error 1.7 px:
    identical to the two-axis fields.
  - Side view (camera rotated 90 deg about x): a uniform D_z of 1000 um moves the image
    13.69 px vertically and D_x 13.82 px horizontally (same view, same scale).
  - `--clip-check` relative coverage 1.02 for both forms.
- Regressions on this build, all passing: two-axis drag and edit actions (pixels identical to
  before), `--select-test`, `--grid-test`, `--rigid-test`, `--refit-test`, `--clamp-test`, the
  exceeding sidecar, and interaction (submit p95 2.6 ms, input-to-present p95 19.2 ms; one run
  showed 4.95 ms while the GPU was 85 % busy with another job).
- Unit tests:
  - protocol 114: 3D round trip; add-axis exactness; 3D bound vs numerical Jacobian; 3D
    refine, clamp and admission;
  - UI `plane_warp` 10: 3D knot solve lands the tissue and respects the limit;
  - Palace bound test (three axes, two levels).

Known gaps:
- Selection, gizmo, multi-knot solve and Refit rigid act on two-axis fields only; on three-axis
  fields the knots are dragged one at a time. The design's "z-slab" rectangle selection is not
  implemented.
- The 3D view shows z displacement through Palace only (as before for x/y).
- Fields with a single knot layer along an axis are not produced by Add z knots (at least 3).

### Step 7: region refinement (levels) (2026-11-23)

Works:
- **Format.** Optional `levels` (further grids over the same axes, summed with the base) and
  `min_reader_version: 2` when they exist. Validation rejects a newer `min_reader_version` and
  more than 4 grids. Old ROZT builds would keep `levels` as an unknown key and render the base
  alone; the reader version is how a reader knows it must refuse.
- **Evaluation.** Every evaluator sums the grids: `displacement3` in the protocol, the WebGL
  shader (up to 4 RGB32F 3D textures), Palace (up to 4 `RayDisplacementLevel`s) and
  `bspline_v1.py`. Box planning and the 3D ray box use the summed |c| bound.
- **Fold limit.** The total bound (base plus levels) is at most 0.25: the edited (base) grid's
  neighbour differences are limited to `0.25 - sum(levels' bounds)` (`base_fold_limit`), which
  drags, the gizmo and admission use.
- **Editing.** Every tool acts on the base grid. **Edit** on a level swaps it into the base
  position locally (`with_base_swapped`; the sum is unchanged, and the order is saved with the
  next edit). Knot handles show the edited grid.
- **Grid group:**
  - **Refine region** adds a zero grid at half the base spacing over the selected knots'
    bounding box (plus the cubic margin), exactly, and makes it the edited grid.
  - A level list shows each grid's knots, spacing and max |c|, with **Edit**, **Merge** (refit
    the level into the edited grid by least squares; previewed with max |delta D|) and
    **Remove** (previewed with max |D_level|).
  - Refine, Coarsen, Extend and Crop act on the edited grid and keep the levels. Refit rigid
    keeps the levels and refits the base to the residual minus their sum. Add z knots requires
    a field without levels.

Evidence (`--levels-test`, same setup as before):
- A 2x2 block selected, then Refine region: 5x5 grid at 4 mm becomes the edited grid; one level
  (the 6x8 grid at 8 mm); `min_reader_version` 2. The mapping is unchanged (max difference
  0.0 um, numpy on a dense grid); panes vs the summed oracle 0.09 / 0.44 / 0.20 %.
- Fine-knot drag: one fine knot changed and the coarse grid was unchanged; total bound 0.192;
  panes 0.07 / 0.00 / 0.08 %. XY shows the edited grid's 25 handles.
- Edit on the coarse level, then a coarse-knot drag: one coarse knot changed and the fine grid
  was unchanged; total bound 0.250 (clamped at the shared limit); panes 0.16 / 0.00 / 0.95 %.
- Merge previewed "max |delta D| = 202.37 um" (numpy: 202.37 um, the fine detail the coarse
  grid cannot hold). Apply left one grid and no `min_reader_version`; panes 0.11 / 0.10 / 0.97 %.
  Undo restored both grids exactly.
- Remove previewed "max |delta D| = 293.25 um"; Cancel saved nothing.
- `bspline_3d_check.py --levels` (every case as two half grids summed by Palace): x1 -11.71,
  x2 -23.10, y1 -11.75 px, sidecar (+0.29, +0.17), origin error 1.7 px, clip relative coverage
  1.02. Identical to one grid.
- Protocol test: levels round-trip with version 2, a newer version is rejected, a level edited
  through the swap sums correctly, the shared limit holds, and Remove, Merge and Refine behave.

Known gaps:
- Refine region needs a knot selection, so it is two-axis only; three-axis fields get no region
  levels yet.
- "Merge" merges into the edited grid, whichever it is, not necessarily the coarser parent.
- Level order in saved documents follows the last edited grid.

## Interaction redesign (2026-11-23, after user feedback on 9876)

The first ribbon mixed modes and checkboxes; users could not tell how to select, the Select
checkbox was non-canonical, "All" did nothing on three-axis fields (it used the two-axis-only
path), single knots barely moved near the fold limit, and the ribbon overflowed. The model below
follows common editors (Blender edit mode, Illustrator direct selection) and applies identically
to two- and three-axis fields, in XY, XZ, YZ and the 3D view.

**One mode.** "Edit knots" (ribbon toggle) shows handles and enables editing; otherwise panes
pan and click as usual. There is no separate Select mode. In edit mode:

| input | effect |
|---|---|
| click a knot | select it (replace) |
| Shift+click / Ctrl(Cmd)+click | add / toggle |
| drag a knot | if it is selected, move the whole selection; otherwise select it and move it |
| drag on empty space | rectangle select (Shift adds, Ctrl toggles) |
| drag the gizmo centre / ring | move / rotate the selection; Alt-drag the centre moves the pivot |
| A / Alt+A or Esc | select all / none (Esc also cancels a running drag) |
| G / R (then drag, click to confirm, Esc to cancel) | move / rotate without aiming at the gizmo |
| Ctrl+Z / Ctrl+Shift+Z | undo / redo |

**Selection is n-D.** A selection is a set of knot indices `[j, i, k]`. In a 2D pane the
rectangle and clicks pick the knots of the shown slab (the knot layer nearest the cut along the
pane normal); the Select menu has **All**, **None**, **Invert**, **Grow**, **Shrink**,
**Slab → all layers** (extend the selection along the pane normal: "all z"). The ribbon shows
"N knots selected". In the 3D view knots are drawn as points (see below) and clicking selects.

**Moving.** Every edit moves the selected knots by a rigid motion in the pane plane (translate,
or rotate about the pivot); one solve handles 1..N knots in two or three components. Selecting
every knot routes to the rigid placement (exact, unlimited); otherwise the coefficients of the
moved knots are solved and the motion is scaled back as a whole at the fold limit ("clamped at
N%").
- **Proportional editing (falloff).** A radius (in knot spacings, ribbon number, default 2,
  0 = off) moves unselected knots within that distance by a smooth weight
  (cubic falloff `w = (1 - (d/r)^2)^2` of the selection's motion). Neighbour differences then stay
  small, so the fold limit is reached only for genuinely large local strains. The fold guarantee
  is unchanged: the combined motion is still scaled back by bisection at the limit.

**Pivot.** Drawn in every pane as a small cross inside the gizmo ring, tooltip "rotation centre:
the selection centre unless moved; Alt-drag to move". The ribbon shows "Pivot: selection centre"
or "Pivot: custom ⟲" (click to reset) as one indicator/button; no unexplained "Reset pivot".

**Compact ribbon** (groups → controls):
- Layer: picker, Add field.
- Edit: "Edit knots" toggle; "N knots selected"; **Select ▾** (All, None, Invert, Grow,
  Shrink, Slab → all layers).
- Transform: **Rotate ▾** (+90, -90, 180, +45, -45, +15, -15, +5, -5, Custom…); proportional
  radius; pivot indicator; "clamped" note. No dx/dy fields (dragging is enough).
- Grid: **Grid ▾** (Refine ×2, Coarsen ×2, Refine region, Extend, Crop, Add z knots, Levels…);
  previews (max |ΔD|, Apply/Cancel) appear inline.
- History: Undo, Redo, **More ▾** (Reset to file, Zero, Refit rigid, Download field, Download +
  placement).
- Display: **Display ▾** (Knots, Arrows, |D| tint, knot size).
- Field readout: one short line, full text in the tooltip.

**3D view.** Knot handles are drawn over the server 3D frame as screen-space points, projected
with the same camera matrix the 3D annotation/landmark overlay uses (ROZT already projects
world points into the 3D pane for landmarks and the 3D box editor). Clicking selects; dragging
moves the selection in the camera's view plane (the 3D analogue of a pane plane), with the same
solve, falloff and fold limit; the frame re-renders on release (live 2D panes follow during the
drag).

**Performance target.** A knot drag on a three-axis field must present the 2D panes within
p95 ~20 ms of input, like two-axis fields: the edit uploads only the control grid; boxes are
planned against the quantised bound and are not refetched while the bound holds.

### Progress: interaction redesign (2026-11-23)

- One "Edit knots" mode, no Select checkbox: click / Shift / Ctrl(Cmd) select, dragging a knot
  moves the selection (an unselected knot is selected first), dragging on empty space draws a
  rectangle, the gizmo centre/ring moves/rotates (Alt-drag moves the pivot), A / Alt+A / Esc,
  G / R start a pointer-following move/rotation confirmed by a click. Holding the temporary-pan
  key still pans. Keys are ignored only while a text field has focus; ribbon menus give up focus
  after a pick (a focused `<select>` would turn A into a type-ahead pick).
- Selection is a set of `[j, i, k]` for two- and three-axis fields; "All" now selects every knot
  of a three-axis field (the old path went through the two-axis-only `axis_indices`). Select
  menu: All, None, Invert, Grow, Shrink (26-neighbourhood in 3D), Extend through all x/y/z
  layers. A grid change clears the selection (indices mean nothing on another grid).
- Every motion (1..N knots, 2 or 3 components) uses one solve (`move_knots_fold_safe3`) with
  proportional falloff (default radius 2 knot spacings, ribbon "Falloff", 0 = off), scaled back
  as a whole at the fold limit; the single-knot clamp path and the two-axis-only solvers are
  gone. On the user's 14a field (fold bound 0.245 as loaded) one knot dragged 60 px moved 164 µm
  alone and 413 µm with falloff 2 (both stop at the limit, bound <= 0.25).
- Refit rigid works for three-axis fields (Horn quaternion fit at interior knots,
  `refit_rigid3`); on 14a it reports a max change of 7.1 µm.
- Compact ribbon: Layer (picker, Add field only when the layer has none) | Edit (Edit knots,
  Select ▾, "N knots selected" / "(whole layer)") | Transform (Rotate ▾ +90 -90 180 ±45 ±15 ±5
  Custom…, Falloff, "Pivot: selection centre" / "Pivot: custom ⟲", clamped note) | Grid ▾
  (Refine ×2, Coarsen ×2, Refine region, Extend, Crop, Add z knots, per level Edit/Merge/Remove;
  previews inline) | History (Undo, Redo, More ▾: Reset to file, Zero, Refit rigid, downloads) |
  Display ▾ (Knots, Arrows, |D| tint, knot size) | Field readout. No dx/dy fields. Arrows off by
  default. The clamped note is shown only for the layer whose knots are selected.
- Drag latency on the user's view (15b + 14a/14b, 23x31x4 knots, XY pane, 30x-20 px): input to
  present p50/p95 20/25 ms without falloff, 23/28 ms with falloff 2 (before this work: 18/31 ms;
  originally ~48 ms frame gap). The knot overlay keys DOM nodes by knot identity and updates
  each node through its own signal, so a falloff drag no longer re-creates dozens of nodes.
- Acceptance: `bspline_browser_acceptance.py` suite on the flatstack pair (select, rigid, clamp,
  drag + edit actions, ribbon, fold, grid, levels, refit, volume) passes, except one borderline
  pixel check: the YZ pane after the fold-limited "far" selection move mismatches 1.03% of
  pixels (limit 1%; mean |delta| 0.36 grey levels; the same pane is 0.85-0.94% in every other
  step and was 0.89% before). The selection test now covers the Rotate menu, A / Alt+A / Esc
  and falloff.

### Progress: knots in the 3D view (2026-11-23)

- `deformation/volume_view.rs` draws the edited layer's knots over the 3D view, projected with
  the server camera through the projection route the 3D box editor uses (4096 points per
  request; a field with more knots shows none in 3D). Click selects (Shift adds, Ctrl toggles);
  dragging a knot moves the selection in the camera's view plane (minimum-norm world motion for
  the screen motion, from the projected axes at the selection centre) with the same solve,
  falloff and fold limit; every knot of a placed layer moves its rigid placement. Handles are
  keyed DOM nodes with one delegated listener (2,852 handles on 14a); they are not re-projected
  during a 2D-pane drag.
- `scripts/bspline/three_axis_edit_check.py` (any shared view with a three-axis layer) checks A /
  Alt+A / Esc, click and "Extend through all z layers", single-knot drags without and with
  falloff, Rotate +5°, 3D handles, 3D click and drag, Refit rigid and its Undo. It passes on the
  user's view (layer 14a).
- Not done: rotation and rectangle selection in the 3D view (rotate from a 2D pane or the Rotate
  menu); the 3D check saw a 3D drag clamped at 12% move its handle by less than a pixel, so
  handle tracking during 3D drags is not verified beyond that.

### Fix: shared views lost their peer images after a republication (2026-11-23)

User report on 9876 (15b + 14a/14b views): only one image visible; XY empty after zooming.
Cause: a saved view pins each image's exact source revision `dataset-vN;<metadata digest>`.
Every catalog republication of a dataset bumps N (the 14 datasets are republished regularly;
the production store is at ~85k), so `/layers/restore` answered 409 "source revision changed",
the UI dropped every peer image and also the rest of the shared view (camera, crosshair,
channels). With only the primary at the default crosshair, XY showed no tissue. This was not
caused by the Deform rendering changes, but it surfaced with them because the 14 datasets were
republished.
Fix (UI): on that 409 the restore resolves each instance's current catalog revision and retries
once; the rebased snapshot replaces the pending shared view (otherwise the image-match check
re-restores in a loop: ~9,800 requests in 20 s in the first attempt) and the status line names
the images shown with republished data. The server's exact-revision rule is unchanged.
Regression check: `scripts/bspline/multi_instance_view_check.py` (read-only, any shared view):
at most one rebase, every visible image channel drawn in some pane, no pane losing content
when zooming in/out in XY, XZ and YZ. It fails on the previous bundle (one 409, empty XY) and
passes on the fixed one on a copy of the user's data (restores [409, 200]; all three images
drawn; 3D frame delivered).

### Knot handles are GPU-instanced (2026-11-23)

User report: the 2D panes were "dirt slow" on the 14a/14b view, XY worst, with knot handles of a
whole grid layer drawn in every pane even when not editing. Cause: every handle was an SVG
element. Glyphs were also culled against the viewport and cached by viewport bounds, so every
pan, zoom or crosshair step recomputed every displayed knot position (iterative solves on the
three-axis grid) and updated thousands of DOM nodes.

Now:
- Handles show only for the edited layer, while Edit knots is on (Display ▾ Knots shows them
  without editing; default off). A three-axis field shows the knot layer nearest the pane's cut.
- 2D panes: handles (|D| colour, selection highlight, hover ring) and displacement arrows are
  one instanced GPU point/segment overlay per pane in the plane renderer (`OverlayChannel::
  DeformKnots`, a channel of the renderer's retained overlay next to objects/tracks). The scene
  is in pane voxel coordinates and rebuilt only when the field, selection, hover, display
  options or the shown knot layer change; pan and zoom only change camera uniforms. With
  unrotated placements a crosshair step that keeps the knot layer reuses the cached glyphs.
- 3D view: the projected knots are drawn by the same point program on a small WebGL canvas over
  the volume pane; picking is a capture-phase pointer listener, so orbiting is unchanged away
  from knots.
- Picking is in code everywhere (nearest handle within a few pixels); there are no per-knot
  DOM elements or DOM events. The hovered knot's label is a DOM tooltip; the selection
  rectangle, gizmo and side-view knot lines stay SVG (few elements, crisper).
- Tests read handle positions from an opt-in hook (`globalThis.__roztTestHooks` →
  `__roztKnotHandles`, `__roztVolumeKnots`), not from the DOM.

Measurements (copy of the user's view on 9877, XY pane, 1600x985, `pane_interaction_profile.py`;
frame gap p50 in ms, zoom / pan / crosshair):

| build | handles | zoom | pan | crosshair |
|---|---|---|---|---|
| before (35154bd) | 4,574 SVG, shown by default | 810 | 1,821 | 362 |
| before | off | 49 | 33 | 77 |
| after | 4,586 GPU (editing) | 80 | 45 | 81 |
| after | off | 62 | 38 | 75 |
| after | 6,729 GPU (editing; 6,097 in XY) | 71 | 49 | 84 |
| after | off | 63 | 42 | 78 |

The main thread was busy 99-100% during navigation before; with handles it is now within a
few percent of the handles-off runs. `pane_interaction_profile.py --baseline <off report>`
fails when a run with handles is more than 1.25x + 10 ms slower than without.

The regression suite found a latent overlay bug: the retained overlay (objects/tracks before,
knots now) set vertex attribute pointers on the default vertex array, which the warp pass also
draws with, and left them enabled. After the overlay's buffer was replaced or deleted (here:
handles hidden), warped tiles in that pane stopped drawing (blank XY). The overlay now disables
its attribute arrays after drawing. Pixel checks hide handles before capturing the canvas
(handles are part of the canvas image now).

### More than four image instances (2026-11-24)

A view (comparison) may hold up to `MAX_IMAGE_INSTANCES` = 32 image instances, and up to
`MAX_ENABLED_IMAGE_CHANNELS` = 32 channels may be enabled at once (both in `newvolim-protocol`).
Every instance keeps its own placement, B-spline sidecar, colour and visibility.

Caps of four removed:
- server layer restore (`/layers/restore`) and per-frame instance overlay recipes;
- portable session: enabled-channel admission (`set_channel_state`, display-state apply) and
  native channel selection (`palace_native_scalar_channels`);
- render planner: native Palace backend capability (`max_enabled_channels`);
- server native service dispatch and `palace-frame` placed multi-source raycasting;
- Palace raycaster: per-channel transfer functions are now one storage buffer of
  `ChannelTF { table device address, min, max, len }` instead of one binding and push
  constants per channel, so the channel count is bounded only by `MAX_RAYCAST_CHANNELS` (32,
  per-ray state); shaders compile for 2..32 channels (unit test);
- refinement pass bound raised (more sources stream more bricks).

Problems found with eight displaced instances in the 2D panes, fixed:
- warped layers were all-or-nothing per pane; their combined 3D boxes approached the decoded
  cache, which thrashed and never completed. Completeness is now per layer; resident boxes of
  an incomplete layer are pinned until that pane's next pass;
- the cache's LRU used a linear deque (O(n) per lookup, and every unpin rescanned all pinned
  entries): now an ordered map of evictable entries only;
- `plan_warp_boxes` results are cached by their exact inputs;
- a stalled acquisition loop now backs off (1.5 s) instead of re-planning continuously;
- the 2D renderer refused a frame when the visible scene alone exceeded the GPU cache budget
  (256 MiB here): visible scenes may now use up to four times the budget (real GPU pressure
  still lowers it via context loss);
- consecutive warp draws of a pane share program, camera, mapping, style and field state.

Acceptance (copy of disk14_16 on 9877, 8 instances, release build):
`multi_instance_view_check.py` passes (every instance drawn in the 2D panes at every zoom step
and in the 3D view). `pane_interaction_profile.py` 8 vs 3 instances, frame gap p50 (ms): zoom
79 / 68, pan 49 / 34, crosshair 112 / 53 (browser frame interval p50 16.7 ms in both).

Remaining limits: crosshair steps with many displaced instances are about 2x slower (each new
cut replans and fetches 3D boxes for every displaced layer); the portable fallback renderers
and the browser WebGPU 3D renderer still bind at most four layers (`LayerRenderLimits(4, 4)`,
four static pages); a pane's warped working set beyond the decoded cache budget loads
progressively (layers appear as they complete).

## Interactive rigid pose editing (2026-11-26)

User feedback: the Rotate dropdown (fixed steps about the image centre) gave too little control,
and a first version with Ctrl/Alt-drag failed on macOS (Ctrl+click is a right click, Option-drag
is taken) and was not self-explanatory. Pose editing now uses visible handles only, and no
gesture anywhere in the UI needs Alt/Option or Ctrl (see "Modifier-free gestures" below).

**Arm a layer.** Right-click a 2D pane on the image, choose it in "Object at pointer", then
"Select for transform" (or "Arm" in the Deform tab's Transform group). The armed layer is the
Deform target (highlighted layer card); the group shows "armed ✕". The reference image cannot
be armed. Esc, or ✕, disarms.

**2D gizmo.** The knot editor's move/rotate gizmo (`features/plane_gizmo.rs`, now shared) is
drawn at the pivot in every 2D pane whose slice holds the pivot; without a pivot it sits at the
layer centre projected into each pane. Panes whose slice does not hold an explicit pivot show a
dashed pivot marker. Fixed screen size, thin lines, transparent centre. A hint line is shown in
each pane while armed.

| Handle | Drag does |
|---|---|
| centre cross | translate in the pane's plane |
| ring (with knob) | rotate about the pivot around the pane normal; the angle is shown |
| square left of the ring | move the pivot; the image stays |

Hovering a handle highlights it and sets the cursor (move, rotate, crosshair). Shift makes a
drag ten times finer (optional). Plain drag elsewhere still pans; the wheel still zooms.
Keys while armed: arrows translate one reference voxel in the active pane's plane (Shift: 10);
`,` / `.` rotate -/+0.5 degrees about its normal (Shift: 2 degrees); Esc disarms.

**Pivot** also from the pane menu ("Set pivot here"), from a pasted copied-position JSON
(`coordinateSpace: datasetPhysical`; `physicalXyz`, or `voxelXyz` of the reference image) in the
Transform group's "paste point JSON" box, or typed in px/py/pz. Empty means the layer centre.
Pivots are kept per layer and stored in the layer's own frame: moving or rotating the layer
carries its pivot along (undo restores both); only the square handle, "Set pivot here" and a
pasted point move it relative to the image. "Select for transform" keeps the layer's own pivot
when it lies on the clicked slice, otherwise it puts the pivot at the clicked point; the active
pane always shows the full gizmo.

**3D view.** The 3D box editor's source-axis gizmo (`view/source_axis_gizmo.rs`,
`AxisDrag`) is drawn at the pivot (or layer centre) of the armed layer: drag an arrow to
translate the layer along that world axis. The point and one step per axis are projected with
the server camera through the annotation handle projection route, exactly as for boxes, so the
browser never reproduces the camera. The pose is sent at most every 250 ms during the drag (no
undo entry) so the server frame follows; release commits one undo step. Rotation in 3D is not
offered: the axis gizmo has no rotation handles; rotate in a 2D pane.

**Preview, commit, undo.** A 2D drag previews by replacing the layer's local transform once per
animation frame; tiles are re-placed from resident textures, nothing is refetched. The server
placement is committed once at release with the pose at drag start as the undo state, so one
drag is one step of the app-wide undo (Ctrl/Cmd+Z). A burst of key nudges is committed 0.4 s
after the last key as one step. Placements are part of the view's image instances, so saved and
shared views keep them.

**Numbers.** The Transform group shows rx/ry/rz (degrees, `R = Rz(z)·Ry(y)·Rx(x)`; entering a
value keeps the pivot fixed) beside the Placement group's x/y/z translation.

**Export.** "Copy pose" (clipboard) and "Save pose" (file `pose_<instance>.json`) write:
`formatVersion`, `kind: "layerPlacement"`, `coordinateSpace: "datasetPhysical"`, `units`,
`dataset`, `layerId`, `instanceId`, `name`, `sourcePath`, `rotationXyzw`, `translationXyz`,
`eulerZyxDegrees`, `placementMatrix` (4×4, the layer's authored physical frame to dataset
physical: `world = R·p + t`), `voxelToPhysicalMatrix` (4×4, level-0 voxel indices to dataset
physical) and `pivotXyz`.

### Modifier-free gestures (2026-11-26)

Every pointer gesture that needed Alt/Option or Ctrl was replaced:

| Before | Now |
|---|---|
| layer pose: Ctrl+drag move, Alt+drag rotate | gizmo centre / ring (above) |
| knot gizmo: Alt-drag centre moves the pivot | drag the gizmo's square handle |
| knots (2D and 3D): Ctrl/Cmd+click toggles | Shift+click adds or removes |
| annotation (Select tool): Alt+click on an edge inserts a vertex | double-click on an edge |
| surface paint: Alt-drag orbits | "Orbit" button in the 3D pane (Shift-drag still pans) |

Keyboard shortcuts with Ctrl/Cmd (undo, redo) and Alt+A (select no knots; Esc does the same)
are unchanged.

### Several layers moved together (2026-11-27)

The armed set may hold several layers, transformed as one rigid body:

- "Select for transform" (pane menu) arms exactly the picked image; Shift-clicking it, or
  "Add to transform selection" / "Remove from transform selection" in the same menu (works on
  every platform), or Shift-clicking a layer card, adds or removes one image. Armed cards are
  outlined in magenta; Deform > Transform shows "armed: N layers ✕". Esc clears the set. The
  reference image cannot be armed.
- The gizmo, key nudges and 3D arrows apply one world transform `G` to every armed layer
  (`pose' = pose.then(G)`, i.e. `world' = G·world`), so relative poses stay exact.
- Pivot of a set: the centroid of the armed layers' centres, or a group pivot set with the square
  handle, "Set pivot here" or (for a single layer) the ribbon fields; it is stored in the first
  layer's frame, so it moves with the set, and belongs to that set (it resets when the set
  changes). Single layers keep their own per-layer pivots.
- The GPU live preview covers every armed layer. One drag (or key burst) is one undo step for
  the whole set (`HistoryFeature::PlacementGroup`).
- "Copy pose" / "Save pose" on an armed layer of a set export a JSON array with every armed
  layer, same schema each, `pivotXyz` the set's pivot.

## Unified selection replaces arming (2026-11-28)

User feedback: the Deform menu was not a normal GUI ("armed", "Save/Copy pose"), the
top-left "what to transform" dropdown is never used, numbers are rarely wanted, and vessels
must be selectable in the views. Now (`features/selection.rs`):

- **One selection** for image layers (held by `PoseTool`) and annotations (the annotation
  store's selected object; for a vessel graph also its nearest edge). Pan tool click in a 2D
  pane: the annotation within 8 px (CPU, shown slice only; same visibility rules as the
  overlay), else the topmost image whose displayed tissue is at the point (one
  `SceneObjectsPick` request with `planeWorldXyz`). Click in 3D: nearest ray hit (mesh or first
  tissue). Shift or Ctrl/Cmd toggles; a click on nothing or Esc clears. Hover (300 ms rest)
  shows the name. The layer list, right-click menu and the vessel edge list are views of the
  same model.
- **Highlight:** selected images get a 2 px magenta outline at their tissue edge in the 2D
  panes: a `highlight` uniform per style batch, four extra texture taps only for highlighted
  batches; a selection change marks panes dirty without rebuilding draw plans.
- **Transform is the selection:** the gizmo shows whenever the selection holds a non-reference
  image (the reference can be selected, never moved). No arming.
- **Deform tab:** Selection (summary, Clear) | Transform (Rotate ▾ in the active pane: ±90°,
  180°, ±15°, turn over; Reset position; Position ▾ panel with rotation in degrees and offset in
  µm or mm for images ≥ 5 mm, rotation centre, copy/paste position) | Deform (Add deformation,
  Edit knots); the knot groups appear only while editing knots. Removed: layer dropdown, Arm,
  Copy pose, Save pose, pivot px/py/pz and the paste-point box.
