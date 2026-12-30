# B-spline transformed image layers

Status: implemented on branch `bspline-transform-layers` (2D panes on the GPU, server Palace 3D;
see *Known limits*). Palace changes are on branch `bspline-transform-layers` of `palace-dev`.

ROZT image layers already compose an authored NGFF calibration with a rigid instance placement.
This branch adds an optional **non-rigid, in-plane displacement** per layer: a uniform cubic
B-spline control grid, evaluated on the GPU in every 2D pane, with an optional knot overlay that
can be dragged to edit the field, undo/reset, a JSON download, persistence in shared views and
bookmarks, and an HTTP export that a Python pipeline can read back.

## 1. Interchange format: `bspline_displacement_v1`

One JSON document per layer. ROZT reads exactly this shape and preserves unknown keys (they are
round-tripped verbatim, so producers may add provenance additively).

```json
{
  "type": "bspline_displacement_v1",
  "frame": "layer_physical_um",
  "axes": ["x", "y"],
  "origin_um": [x0, y0],
  "spacing_um": [sx, sy],
  "shape": [ny, nx],
  "ctrl_um": [ [[dx_00, ..., dx_0(nx-1)], ..., [dx_(ny-1)0, ...]],
               [[dy_00, ...], ...] ],
  "basis": "uniform_cubic_bspline",
  "knot_origin_offset": -1
}
```

* `ctrl_um` has shape `[2][ny][nx]`: component 0 is the displacement along `axes[0]` (x),
  component 1 along `axes[1]` (y). Row index `i` follows `axes[1]`, column index `j` follows
  `axes[0]`. Values are micrometres.
* Knot `(i, j)` sits at `(x0 + j*sx, y0 + i*sy)`.
* `axes` may name any two distinct axes of `x`, `y`, `z` (e.g. `["x","z"]`); the field is
  constant along the third axis. The primary case, and the only one with knot editing, is
  `["x","y"]` (constant in z), edited in the XY pane.
* Defaults when omitted: `frame` = `layer_physical_um`, `axes` = `["x","y"]`,
  `basis` = `uniform_cubic_bspline`, `knot_origin_offset` = `-1`. Other values are rejected.
* **Three axes** (since 2026-11-23): `axes` may list three axes, e.g. `["x","y","z"]`, with one
  displacement component per axis.
  - `origin_um` and `spacing_um` have three entries; `shape` is `[nz, ny, nx]`.
  - `ctrl_um` is `[3][nz][ny][nx]`, and knot `(i, j, k)` sits at
    `(x0 + j*sx, y0 + i*sy, z0 + k*sz)`.
  - Two-axis documents are unchanged.
* **Levels** (since 2026-11-23): optional `"levels": [{"origin_um", "spacing_um", "shape",
  "ctrl_um"}, ...]`.
  - These are further grids over the same axes, summed with the base grid
    (`D = D_base + sum D_level`); at most 8 grids in total (4 before 2026-12-20).
  - Writers set `"min_reader_version": 2` when levels are present. Readers reject a document
    whose `min_reader_version` exceeds what they implement (ROZT and `bspline_v1.py`: 3).
  - The editor may store any of the grids in the base position; only the sum is meaningful.
* **Encoded grids** (since 2026-12-16, reader version 3): any `ctrl_um` (base or level) may be
  `{"encoding": "f64le_shuffle_zlib_base64", "shape": [components, (nz,) ny, nx], "data": "..."}`
  instead of nested arrays: the same values in the same `[component][(z)][y][x]` order as
  little-endian f64, byte-shuffled (all first bytes, then all second bytes, ...), zlib-compressed
  (RFC 1950) and base64-encoded. It is lossless; `f32le_shuffle_zlib_base64` (4-byte values) is
  also read. ROZT writes grids of at least 64 values this way and then sets
  `"min_reader_version": 3`; smaller grids stay nested arrays. Readers keep accepting nested
  arrays, so documents written by the pipeline need no change. `bspline_v1.py` has
  `ctrl_array()` / `encode_ctrl()`. On whole-organ views (76 three-axis fields) the grids shrink
  about 5x.
* The fold limit (section 11) applies to the sum: the bounds of the base and of every level add
  up to at most 0.25.
* Validation: finite values, positive spacing, `ctrl_um` exactly `[components][(nz)][ny][nx]`,
  and the size limits below.

### Size limits (2026-12-20)

Blockflow defines the following limits in `crates/blockflow-bspline`. ROZT re-exports them through `newvolim-protocol`.

| Limit | Value | What sets it |
|---|---|---|
| grids per field (`BSPLINE_MAX_GRIDS`) | 8 | one sampler per grid in the 2D warp shader (texture units 1..8, displacement map on 9; WebGL2 guarantees 16); the 3D raycaster's level loop (`MAX_DISPLACEMENT_LEVELS`, injected into the shader) |
| knots per axis (`BSPLINE_MAX_KNOTS_PER_AXIS`) | 1024 | 3D texture size (WebGL2 guarantees 256, desktop GPUs 2048+; the viewer checks `MAX_3D_TEXTURE_SIZE` before uploading and names the grid if it does not fit); the refits factor one `n x n` matrix per axis |
| control points per grid (`BSPLINE_MAX_CONTROL_POINTS`) | 262 144 (65 536 before) | also the bound on an encoded grid's declared shape before inflating it (no zlib bombs) |
| control points per field (`BSPLINE_MAX_TOTAL_CONTROL_POINTS`) | 524 288 | payload: at three components of incompressible f64 the encoded document is at most 16.8 MB (measured 14.7 MB; nested arrays would be 29.9 MB), inside the 32 MiB limit of the deformation PUT (`DEFORMATION_BODY_LIMIT`, raised from axum's 2 MiB) and of the snapshot routes |

Measured costs at the limits: encoding the largest field 1.8 s, decoding 0.08 s; coarsening a
1024 x 16 x 1 grid about 4 s and 1024 x 64 x 1 about 16 s (dominated by evaluating the fine field
on the dense sample grid; the least-squares solve now factors one matrix per axis for all sample
lines, bit-identical to the former per-line solve). The 3D raycaster accepts up to 2^24
coefficient floats (64 MiB, half of Vulkan's guaranteed storage range) over all displaced
sources of one frame (2^22 before: whole_v19b's 76 fields, 2.2 M control points = 6.6 M floats,
were refused) and stores buffer offsets as u32 bits, exact past 2^24 words.
A snapshot (shared view, restore) still carries every layer's field in one 32 MiB body: typical
whole-organ views are about 1 MB encoded, but many fields near the per-field limit would not fit.

### Exact convention

For a point `p` in the layer's physical frame:

```text
t_x = (p_x - x0) / sx                t_y = (p_y - y0) / sy
D(p) = sum_{i=0}^{ny-1} sum_{j=0}^{nx-1}  B3(t_x - j) * B3(t_y - i) * ctrl_um[:, i, j]

B3(u) = 2/3 - u^2 + |u|^3/2      for |u| < 1
      = (2 - |u|)^3 / 6          for 1 <= |u| < 2
      = 0                        otherwise
```

Control points outside the stored grid are **zero** (no clamping, no mirroring): the field
decays to zero within two spacings outside the grid. Equivalently, with `b = floor(t)` and
`f = t - b`, only control indices `b-1 .. b+2` (`knot_origin_offset = -1`) contribute, with the
standard weights

```text
w0 = (1-f)^3/6   w1 = (3f^3 - 6f^2 + 4)/6   w2 = (-3f^3 + 3f^2 + 3f + 1)/6   w3 = f^3/6
```

Note: this is the plain B-spline sum of the stored coefficients. It is *not* an interpolating
spline: `D` at a knot is `4/9*c_k + 1/9*(edge neighbours) + 1/36*(diagonal neighbours)`. A
`scipy.ndimage.map_coordinates(order=3)` resampling of a grid of *values* (which prefilters) is a
different field; write the coefficients you mean.

**Semantics (pull-back).** The layer content displayed at layer-physical point `p` is the layer
sampled at `p + D(p)`. Tissue that sits at `q` in the undisplaced layer therefore appears near
`q - D(q)`.

**Frame `layer_physical_um`.** The layer's own NGFF physical coordinates in micrometres: level-0
voxel index `(i, j, k)` has its centre at `translation0 + index * scale0` (NGFF voxel-centre
convention, x/y/z order), *before* ROZT's rigid instance placement. Placement, if any, is applied
after the displacement, so moving or rotating a layer carries its field with it. (ROZT internally
uses corner-based continuous voxel coordinates; the half-voxel offset is handled by the renderer.)

The full per-sample mapping from a pane point (reference voxel `r`) to the displaced layer's
level-`k` voxel is

```text
world = reference.voxel_to_world(r)
p     = placement^-1(world) - scale0/2           (layer_physical_um)
q     = p + D(p)
voxel = level_k.world_to_voxel(placement(q + scale0/2)),   sampled nearest (floor of the
                                                           corner-based coordinate)
```

### Worked example

`origin_um = [1000, 2000]`, `spacing_um = [500, 400]`, `shape = [3, 4]`, all controls zero except
`ctrl_um[0][1][2] = 100` (dx at knot `i=1, j=2`, located at `(2000, 2400)`) and
`ctrl_um[1][1][1] = -60` (dy at knot `i=1, j=1`, at `(1500, 2400)`).

At `p = (1875, 2500)`: `t = (1.75, 1.25)`, `b = (1, 1)`, `f = (0.75, 0.25)`; contributing
columns `j = 0..3`, rows `i = 0..3`.

```text
x weights (f=0.75), j=0..3: 0.0026042  0.3151042  0.6119792  0.0703125
y weights (f=0.25), i=0..3: 0.0703125  0.6119792  0.3151042  0.0026042
D_x = wy[i=1] * wx[j=2] * 100 = 0.6119792 * 0.6119792 * 100 =  37.45185 um
D_y = wy[i=1] * wx[j=1] * -60 = 0.6119792 * 0.3151042 * -60 = -11.57023 um
```

So the pixel displayed at `(1875, 2500)` shows the layer's content from `(1912.45, 2488.43)`.
At the knot `(2000, 2400)` itself, `D_x = (2/3)^2 * 100 = 44.444 um` and
`D_y = (1/6)(2/3) * -60 = -6.667 um`. These numbers are unit tests on both sides
(`crates/newvolim-protocol/src/coordinates/bspline.rs`, `scripts/bspline/bspline_v1.py`).

### Reference implementation

[Blockflow’s B-spline crate](https://github.com/henriksson-lab/blockflow/tree/2fae90fb275a78e4bfb7dc29a1945cc4811b60fb/crates/blockflow-bspline) owns the field document, evaluation, Jacobians (`jacobian3`, `det`, `det_in_plane`) and fold bounds.
ROZT re-exports the field types through `newvolim-protocol`. Import `newvolim_protocol::BSplineEdit`
to apply the viewer’s edit acceptance rules with `admit_edit`. The stitching pipeline uses the shared crate through `ulf_core`.

`scripts/bspline/bspline_v1.py` (numpy only) reads/writes the document, evaluates `D`, and is the
oracle used by the browser acceptance test. Copy or import it from the stitching pipeline:

```python
from bspline_v1 import BSplineDisplacement
f = BSplineDisplacement.from_json("upper.ome.zarr/bspline_displacement_v1.json")
dx, dy = f(px_um, py_um)                     # arrays
doc = f.to_json(provenance={"fit": "..."})   # extra keys are preserved by ROZT
```

## 2. Where ROZT reads a field

When an image layer (the primary image or an added instance) is opened, ROZT looks in its dataset
root for, in order:

1. `<dataset>.ome.zarr/bspline_displacement_v1.json`
2. the root group attribute `bspline_displacement_v1` (Zarr v3 `zarr.json` `attributes`, or v2
   `.zattrs`).

An invalid document is reported in the server log and ignored. A field supplied in a shared view
or bookmark (`imageInstances[*].deformation`, same JSON) replaces the sidecar when that view is
restored.

## 3. Rendering

### 2D (XY, XZ, YZ) — GPU, retained WebGL2 renderer

A layer that carries a field is drawn by a dedicated warp path in the retained plane renderer
(`crates/newvolim-ui/src/app/view/plane_gl_warp.rs`):

* **CPU planning** (`crates/newvolim-ui/src/plane_warp.rs`, `raw_plane_pipeline/warp.rs`):
  the visible pane rectangle is sampled on a lattice (about four samples per storage chunk),
  mapped through the affine calibration, and every storage chunk any pane pixel can read is
  collected. Planning uses a *quantised displacement bound* (max |control|, rounded up to 64 um,
  plus 64 um) rather than the exact knots, so knot edits inside the bound reuse every planned
  resource. Only the axis nearly normal to the pane is cropped (XY: one z slice; XZ/YZ: a band
  of the displaced y/x range, quantised to 8 voxels); in-plane axes keep whole chunks so panning
  reuses textures.
* **Resources**: each planned (chunk box, channel) becomes one `TEXTURE_3D` (`R32UI` or `R32F`)
  keyed by its immutable source identity and voxel box (`PlaneSampleId::Warp`). The field is a
  tiny `RG32F` texture keyed by `instance:dataset:revision`. Boxes go through the renderer's
  normal upload budget, LRU eviction and GPU byte accounting.
* **Fragment shader**: pane point -> layer physical (exact affine coefficients computed in f64
  on the CPU) -> `+ D` (16 `texelFetch` of the control texture, cubic weights) -> level voxel
  (affine) -> `floor` -> `texelFetch` if inside this box, else `discard`. Box quads overlap but a
  fragment samples exactly one box, so nothing is blended twice. Sampling is nearest-neighbour,
  identical to the native 2D path.
* **Cache/revision authority**: the layer's deformation `revision` is part of the presentation
  key; the quantised bound is part of the content key. A knot edit therefore restyles retained
  warp tiles (new control texture, no fetch, no 3D upload) and is visible on the next frame; an
  edit that exceeds the bound replans and fetches the extra chunks behind the previous image.
  Server revisions are process-unique (time-seeded); browser-local edit revisions use a disjoint
  range (`>= 2^62`).
* Optional **|D| tint** (layer card, `|D| tint um`) blends a blue-green-red colour map of the
  displacement magnitude over the warped pixels.

### 3D (server Palace raycaster)

The native Palace scalar raycaster (`palace-dev`, commit on branch `bspline-transform-layers`)
evaluates the same field per ray sample:

* `palace_core::operators::raycaster::RayDisplacement` (axes, origin, spacing, shape, an offset
  from Palace's zero-origin source-physical frame to the field frame, a unit scale and the
  coefficients) and `raycast_multi_placed_displaced`; the shader gains an optional
  `DISPLACEMENT_BINDING` storage buffer and `displace_point(channel, p)` applied to every
  source-physical sample point before voxel lookup. Without a field the shader is compiled
  exactly as before (the define is absent).
* `palace_frame::ScalarTransfer.displacement: Option<ScalarDisplacementKey>`: a content key of a
  field registered with `palace_frame::register_scalar_displacement`, keeping `ScalarTransfer`
  `Copy` and making its equality (the native graph cache authority) change with the field.
  Displaced sources always use the placed multi-source raycaster (also for a single source).
* ROZT passes each displaced layer's field with its authored level-0 origin as offset (Palace
  places voxel centre `i` at `i * spacing`, so `p_ngff = p_palace + translation0`) and converts
  micrometres into the dataset's authored unit.
* The 3D frame is re-requested when a knot edit is committed (pointer-up), not during the drag.

The browser WebGPU volume path and the portable (non-native) server path still ignore the field.

## 4. Knot display and editing

In the layer card of a displaced layer (sidebar, expand the image layer):

* **Knots** / **Arrows** toggle the overlay. Each knot is drawn where its tissue is currently
  displayed, i.e. the solution `x` of `x + D(x) = knot` (fixed-point iteration). The arrow runs
  from the undisplaced knot position to that point, coloured by |D|.
* **Edit**: with Edit on, drag a knot in the **XY pane**. The control coefficient is solved so the
  knot's tissue lands exactly under the pointer (`D` is linear in one coefficient), and the
  workspace layer is updated optimistically every pointer move; the GPU re-renders on the next
  frame. Pointer-up commits the grid (`PUT .../layers/{layer}/deformation`). Panning still works
  away from knots.
* **Fold limit**: a drag clamps the knot's coefficients (both components) so that every
  neighbour difference over the knot spacing stays <= `BSPLINE_MAX_JACOBIAN_ENTRY` = 0.25
  (knots outside the grid count as zero). The knot then stops following the pointer, and the card
  shows "knot (i, j) clamped at the limit". The card always shows the live fold bound and marks
  a loaded grid that exceeds the limit. See section 11.
* **Undo** (per layer, 128 steps), **Reset to file** (reload the dataset sidecar), **Zero**, and
  **Download JSON** (the edited `bspline_displacement_v1` document with a `rozt` provenance block:
  instance, dataset, source path/revision, revision, export time).

## 5. Sharing, persistence and export

* **Shared views / bookmarks**: `SavedImageInstance.deformation` (optional, same JSON) is written
  by *Share* / *Save* and restored with the view. A link is `http://HOST:PORT/?sharedView=TOKEN`.
  `GET /v1/shared-views/{token}` returns the frozen snapshot; the user's edited grid is
  `view.snapshot.imageInstances[k].deformation`.
* **Durable export (independent of the browser's view scope)**: every committed edit is written to
  `<state-dir>/layer-deformations/<primary dataset id>/<instance id>.json` (atomic replace) and
  appended to `history.jsonl` beside it.
* **HTTP**:
  * `GET /v1/datasets/{dataset}/deformations` -> `{"live": [...], "saved": [...]}`; `saved` lists
    the durable records (`primaryDatasetId`, `layer.{instanceId, datasetId, sourcePath,
    deformation.{revision, origin, field}}`, `savedAtMs`, `reason`). `live` is the calling
    client's own session.
  * `PUT /v1/datasets/{dataset}/layers/{layer}/deformation` body `{"field": {...} | null,
    "reason": "..."}` replaces/removes a live layer's field.
  * `POST /v1/datasets/{dataset}/layers/{layer}/deformation/reload` reloads the sidecar.

Python read-back:

```python
import json, urllib.request
r = json.load(urllib.request.urlopen(f"{origin}/v1/datasets/{primary_id}/deformations"))
for rec in r["saved"]:
    field = rec["layer"]["deformation"]["field"]      # bspline_displacement_v1
```

## 6. Opening a two-layer B-spline view

Test data (written by `scripts/bspline/make_test_pair.py`) lives in
`/husky/otherdataset/teresa/ahlgren/stitched/slab_face_fitting_v1/bspline_test/flatstack_v4_15b_16b/`:
`lower.ome.zarr` and `upper.ome.zarr` are the 15b/16b flat-chain stack split at
`nA = round(thickness_mm[0]/0.04) + 1 = 56` (both keep the full 122-slice grid, the other piece
zeroed, so they overlay exactly), and `upper.ome.zarr/bspline_displacement_v1.json` is a synthetic
field (6x8 knots, 8 mm spacing, |c| up to 200 um).

1. Open the lower image, choose `flatstack_v4_15b_16b-upper` in **Add image…**, press **Add**, or
2. publish a shared view with both instances and open the printed link:

   ```text
   python3 scripts/bspline/publish_bspline_view.py --origin http://HOST:PORT \
       --primary flatstack_v4_15b_16b-lower --instance flatstack_v4_15b_16b-upper \
       [--field my_fit.bspline_displacement_v1.json] [--cut-z 56] [--zoom 2]
   ```

   (`--field` puts a pipeline's grid into the view instead of the dataset sidecar), or
3. add `--bookmark "Default view"` to make it the dataset's default two-layer view.

To read the user's edits back:

```text
python3 scripts/bspline/fetch_edits.py --origin http://HOST:PORT \
    --primary flatstack_v4_15b_16b-lower --out edits/          # durable saved edits
python3 scripts/bspline/fetch_edits.py --origin http://HOST:PORT --shared-view sv_... --out edits/
```

## 7. Evidence

All runs: release builds, branch server on `127.0.0.1:9877`
(`scripts/bspline/serve-bspline-test.sh`), headless Chrome with
`--use-angle=vulkan --enable-features=Vulkan --ignore-gpu-blocklist`; the renderer reports
`ANGLE (NVIDIA, Vulkan 1.4.357 (NVIDIA Quadro RTX 5000))`, i.e. hardware WebGL2, not SwiftShader.
Data: the 15b/16b split pair above (40 um voxels, 4-level pyramid, uint16, 3 channels).
Reports and images are in `docs/bspline-evidence/`.

### 2D pixel oracle (`scripts/bspline/bspline_browser_acceptance.py`)

The script publishes a shared view (reference hidden so only the displaced layer is drawn), waits
for the renderer to present warped tiles, reads each pane's exact camera and backing rectangle
from the renderer diagnostics, reads the workspace canvas losslessly, and compares every pane
pixel with an independent numpy rendering (`bspline_v1.py` field, NGFF metadata, Zarr level read
directly, nearest sampling, same LUT). A pixel mismatches if any channel differs by > 3/255; only
pixels where the reference shows tissue count. The same comparison against the *undisplaced*
layer is the control.

| case | pane (level) | scientific px | mismatch, displaced | mismatch, undisplaced control |
|---|---|---|---|---|
| DPR 1, zoom 1 | XY (1) | 15 213 | 0.09 % | 50.3 % |
| | XZ (0) | 24 058 | 0.44 % | 38.0 % |
| | YZ (0) | 10 925 | 0.20 % | 44.7 % |
| DPR 2, zoom 4, z = 70 | XY (0) | 722 678 | 0.03 % | 51.1 % |
| | XZ (0) | 604 335 | 0.00 % | 21.1 % |
| | YZ (0) | 341 007 | 0.00 % | 29.6 % |

Mean absolute differences are 0.25–0.37/255 (8-bit rounding); the residual mismatches are
nearest-neighbour ties at voxel borders (float32 shader vs float64 oracle).

**Knot drag** (DPR 1, `--drag`): Edit is enabled through the layer card, the XY knot nearest the
pane centre is dragged 25 x -15 CSS px with 30 pointer moves. Exactly one control point changed
(`(i, j) = (3, 2)`), the commit was persisted (`reason = "knot drag"`) and returned by
`GET .../deformations` (`saved`), and the re-rendered panes match the oracle evaluated with the
*saved* grid: XY 0.04 %, XZ 0.00 %, YZ 0.78 % mismatch, whereas the pre-drag grid now mismatches
by 87–92 %. During the drag the renderer uploaded only control-grid textures (32) — no source
fetch was needed while the edit stayed inside the planning bound; this (very large) drag exceeded
it and replanned once.

**Interaction** (warm pan + wheel zoom, 60 + 20 inputs): no texture or warp-volume uploads; submit CPU p95 2.2 ms (DPR 1) / 1.3 ms (DPR 2); input-to-present p95 17.9 ms /
15.9 ms; GPU timer per frame 0.06 ms (DPR 1, XY at level 1) / 0.43 ms (DPR 2, 3200x2000 backing,
all three panes at level 0). Aggregate GPU high-water 24 MB / 15 MB. First displaced image after
opening the shared view (including view restore and the first 3D frame request): 3.8–4.2 s.

### Maintained retained-2D harness (`scripts/retained_2d_acceptance.py`)

Run with `--shared-view warped=<two-layer view> --require-hardware` (ANGLE/Vulkan flags as above):
**PASS at DPR 1 and DPR 2.** First scientifically useful image 2.2 s / 3.0 s (settled 3.0 / 3.8 s);
warm camera CPU p95 1.2 / 1.9 ms; input-to-present p95 10.3 / 8.8 ms; median frame gap 16.2 /
16.6 ms; zero warm source requests, uploads, plan builds, descriptor allocations, scene installs and
evictions; display-only LUT edits upload nothing; WebGL context loss is recovered (warped boxes are
re-uploaded from retained CPU values); aggregate GPU high-water 16 / 40 MB. (The same run's
single-image `plain` case on the zero-filled lower piece fails fixture-specific checks — label/object
fixtures, two tabs, a blank XY slice at the default cut — that do not apply to this test data.)
Summary: `docs/bspline-evidence/retained-2d-matrix-summary.json`.

**Regression of the unchanged native tile path** (`--oracle-primary --cut-z 30`): the undisplaced
reference layer, drawn by the ordinary tile path in the same scene, matches the same independent
oracle (XY 0.68 %, XZ 0.00 %, YZ 0.11 % mismatch).

**Default view**: `publish_bspline_view.py --bookmark "Default view"` creates a bookmark that a fresh
`/?dataset=flatstack_v4_15b_16b-lower` opens automatically with both layers; the warp path
presented 12/20/32 warped boxes in XY/YZ/XZ.

### 3D (`scripts/bspline/bspline_3d_check.py`)

Shared views that differ only in the control grid (uniform grids make `D` constant inside the
grid) are opened and the server's *final* Palace frame (`palace-vulkan`) is captured. The
reference image stays visible with an out-of-range window (the native route needs it) so only the
displaced layer contributes. Measured by phase correlation against the zero grid:

| grid | image shift (x, y) px |
|---|---|
| D = (+1000, 0) um | (-11.71, -0.02) |
| D = (+2000, 0) um | (-23.10, +0.01) |
| D = (0, +1000) um | (-0.00, -11.75) |
| sidecar grid (|c| <= 200 um, smooth) | (+0.29, +0.17), mean abs. difference 0.68/255 |

The shift is linear in D, axis-separated, and opposite to D (pull-back). For the frame origin a
step grid (D_x = 2000 um left of x = 819 um, 0 right of it) was used: the half-step position in
the 3D frame (from banded phase correlation) is 1.7 px (145 um) from its expected screen position,
which is derived by registering an independent top-down projection of the Zarr data at the scale
measured above (the band estimator alone shows ~2 px bias on exact 2D references). A frame or unit
error would be > 100 px.

### Unit tests

`cargo test --release -p newvolim-protocol` (field evaluation, worked example, JSON round trip),
`cargo test --release -p newvolim-ui --lib plane_warp` (pull-back mapping, conservative box
planning in XY/XZ/YZ against every sampled pixel, crop, knot solve), `cargo test --release -p
newvolim-api-contracts`, `python3 scripts/bspline/bspline_v1.py` (worked example). The only
failing UI test, `ownership::ui_modules_use_explicit_interfaces_and_session_commands`, fails
identically on the base commit (`features/labels/surface_paint_view.rs`).

## 8. Building, serving and deploying

Build and serve this branch (release only; separate target dir, port and state):

```text
cd /data/henriksson/github/claude/newvolim-bspline
git -C palace-dev log -1 --oneline        # palace-dev clone on branch bspline-transform-layers
export CARGO_TARGET_DIR=/big/henriksson/cargo-target/newvolim-bspline
cargo build --release -p newvolim-server
(cd crates/newvolim-ui && NO_COLOR=false trunk build --release)
scripts/bspline/serve-bspline-test.sh     # 127.0.0.1:9877, state in /big/henriksson/temp/rozt-bspline
```

The worktree's `palace-dev` is a separate clone of the nested Palace repository (it is
git-ignored here). The Palace part of this feature is one commit, also exported as
`patches/palace-dev-bspline-displacement.patch`; it applies cleanly (`git apply --check`) to the
main checkout's `palace-dev` working tree as of this branch. For deployment on 9876 the Palace
patch must be applied in the `palace-dev` that build uses, then the ROZT branch merged and the
usual `scripts/build-ui-release.sh` + `scripts/serve-teresa.sh` run. No state migration is needed:
new fields are optional and additive (`deformation` in layer summaries and saved image
instances), edits are stored in a new `<state-dir>/layer-deformations/` directory.

Merge check (2026-11-23): the main checkout's uncommitted work (tracked diff and untracked
sources) applies cleanly on top of this branch, and with both Palace working trees combined
(main `palace-dev` working tree + this patch) `cargo check --release` passes for
`newvolim-server` and for `newvolim-ui` (wasm32). It was not built or browser-tested in that
combined form.

## 9. Known limits

* 3D: only the server's native Palace raycaster applies the field; the browser WebGPU volume
  renderer and the portable fallback render the layer undisplaced. The ray box is the source box
  dilated by `unit_scale * max |c|` per field axis (section 11), so displaced content is not
  clipped at the box faces. The native route is used only while the reference image is visible (pre-existing ROZT behaviour);
  to see just the displaced layer in 3D, keep the reference visible with an out-of-range window.
  3D sub-millimetre placement of a non-uniform field was checked to ~150 um, not pixel-exactly.
* Knot editing is in panes whose two axes are the field's axes (XY for `["x","y"]`). XZ/YZ panes
  render the displacement correctly and show the nearest knot row as dashed lines, without
  handles.
* Nearest-neighbour sampling only (as the native 2D path).
* Live layer state is per browser view scope; pipelines should read `saved`, a shared view, or a
  downloaded JSON.
* A displaced layer is only drawn once all of its planned boxes are resident (no partial warped
  frame); first useful image was 2.2–4 s on a cold cache in the tests above.
* Not covered by browser tests here: transient source failures during warp-box fetch (they use
  the same block-cache transport and retry as the oblique path), remote latency, tab return.
* Pre-existing (also on the base build): opening a comparison view whose *reference* image is
  hidden fails the server 3D frame with `409 ... scene has no image layer N`.
* Edits are clamped at the fold limit (section 11). A grid loaded from a sidecar or a shared view
  is shown unaltered even if it exceeds the limit; the card marks it.

## 10. Merged main acceptance (2026-11-23)

Build: `main` at 4d6674b (WIP snapshot b8b2998 + merge of this branch; `palace-dev` 405242e),
release server and trunk bundle from the main checkout, served on `127.0.0.1:9877` with fresh
state in `/big/henriksson/temp/rozt-bspline-main/`. Same headless Chrome + ANGLE/Vulkan
(`NVIDIA Quadro RTX 5000`, hardware) and the same 15b/16b data as section 7. The GPU was shared
with an unrelated fitting job (13 GB, 20-40 % utilisation) during all runs. For comparison the
unmerged branch build (577c851) was served on `127.0.0.1:9879` with its own state.

Note: the acceptance scripts need dataset ids (`ds_...`) for `--primary/--instance`. With a
dataset *name* as `--instance`, the name is written into the shared view's `datasetId` and the UI
stays at "Validating comparison sources..." (all panes "Loading..."); the same happens on the
branch build.

| check | result |
|---|---|
| `cargo test --release -p newvolim-protocol` | does not compile on main: `src/tests.rs:279` match lacks `AnnotationSemantic::Box3d` (added by the WIP snapshot). With a one-line local arm (not committed): 104 passed, incl. 4 `coordinates::bspline` tests |
| `cargo test --release -p newvolim-ui --lib plane_warp` | 5 passed |
| `cargo test --release -p newvolim-ui --lib` | 178 passed, 1 failed: `ownership::...ui_modules_use_explicit_interfaces_and_session_commands` (`features/labels/surface_paint_view.rs`, pre-existing as before) |
| `cargo test --release -p newvolim-api-contracts` | 11 passed |
| `python3 scripts/bspline/bspline_v1.py` | worked example D = (37.452, -11.570) |
| 2D oracle DPR 1, zoom 1 | PASS. XY(L1) 0.09 %, XZ 0.44 %, YZ 0.20 % mismatch (controls 50.3 / 38.0 / 44.7 %), identical to section 7; first warped image 4.3 s |
| knot drag (DPR 1) | PASS. one knot (3, 2) changed, persisted (`knot drag`), re-render vs saved grid XY 0.04 %, XZ 0.00 %, YZ 0.78 % (stale grid 87-92 %) |
| interaction (DPR 1 / DPR 2 zoom 4) | no warp/texture uploads; submit CPU p95 2.4 / 1.2 ms; input-to-present p95 20.8 / 17.3 ms |
| 2D oracle DPR 2, zoom 4, z = 70 | PASS. 0.03 / 0.00 / 0.00 % (controls 51.1 / 21.1 / 29.6 %); first image 3.9 s |
| native tile path (`--oracle-primary --cut-z 30`) | PASS. 0.68 / 0.00 / 0.11 % |
| 3D `bspline_3d_check.py` | PASS. shifts bit-identical to section 7 (x1 -11.71, x2 -23.10, y1 -11.75 px; sidecar (+0.29, +0.17)) |
| `fetch_edits.py` saved round trip | PASS. exactly knot (3, 2) differs from the sidecar; file parses with `bspline_v1.py` |
| retained-2D harness, two-layer view (reference visible) | DPR 1 PASS (first useful image 2.4 s, camera CPU p95 1.4 ms, i2p p95 12.8 ms). DPR 2 PASS/FAIL alternating on the 2 ms camera-CPU limit (1.8-2.5 ms), same on the branch build (1.9-2.3 ms) |
| retained-2D harness, reference hidden | FAIL "raw planes did not settle" (shared restore pending); same on the branch build |
| default-view bookmark | opens both layers with 36 knots |
| plain single dataset | renders (2D + Palace 3D) |
| WIP: `test_box_annotation_browser.cjs` | PASS (create, 3D/slice drag commit once, Escape, XZ/YZ handles, Undo, reload) |
| WIP: 2D context menu | opens with channel/opacity/colour controls; `test_plane_context_browser.cjs` needs a red+green fixture and is not applicable to this data |

Defects found (present identically on the branch build, so not caused by the merge; fixed
below):

* **Undo** in the layer card does nothing and stays disabled after a knot drag, and
  **Reset to file** POSTs `.../datasets/<primary name>/layers/1/deformation/reload` and gets 400,
  while the drag commits to `layers/3`. The card's buttons use a different `layer_id` (1) from the
  one the drag path pushes undo state under and commits to (3). The view was opened from a
  shared view; `features/deformation.rs` (`undo`, `reset_to_file`, `can_undo`). Zero was not
  tested.
* Cosmetic: `#[cfg(feature = "ui-pane-profile")]` is rendered as text above the status bar
  (`view/workspace_components.rs:305`, since 2026-11-02).

Evidence: `/big/henriksson/temp/rozt-bspline-main/evidence/` (reports) and `.../smoke/`.

### Fixes and re-run (2026-11-23)

* 3a7d7c9: the layer card is keyed by instance and outlives scene reinstalls that renumber layer
  ids; its Undo / Reset to file / Zero / Download now resolve the instance's current layer id.
* 81a47c9: undo stacks (128 per layer) are keyed by primary dataset + instance, not layer id.
* 06f7064: `AnnotationSemantic::Box3d(_) => None` in the protocol test (a box has no annotation
  coordinate system); `cargo test --release -p newvolim-protocol` compiles, 104 passed.
* e5f5289: the `ui-pane-profile` gate moved from inside `view!` (where it rendered as text and
  gated nothing) into a Rust block; the page no longer contains the text.
* 80f2d4a: `bspline_browser_acceptance.py --edit-actions` presses Undo, Zero, Reset to file,
  Undo, Undo after the drag and checks the saved grid and pixels after each.

Re-run on the rebuilt release UI (server unchanged), `127.0.0.1:9877`, fresh state, DPR 1. With
the stray text gone the panes are 8 px taller at the default 1600x1000 viewport, so the numbers
below use `--height 985`, which reproduces the earlier pane geometry exactly:

| step | saved record | XY / XZ / YZ mismatch vs expected grid |
|---|---|---|
| initial (file grid) | - | 0.09 / 0.44 / 0.20 % (controls 50.3 / 38.0 / 44.7 %) |
| knot drag | `knot drag`, one knot (3, 2) | 0.04 / 0.00 / 0.78 % vs saved grid |
| Undo | `undo`, equals file grid | 0.09 / 0.44 / 0.20 % (as initial); Undo disabled again |
| Zero | `zero field`, all zero | 0.00 / 0.00 / 0.03 % vs zero grid |
| Reset to file | `reset to sidecar`, equals file grid | 0.09 / 0.44 / 0.20 % |
| Undo | `undo`, all zero | 0.00 / 0.00 / 0.03 % |
| Undo | `undo`, equals file grid | 0.09 / 0.44 / 0.20 % |

Saved grids match the expected grid exactly (max difference 0 um) at every step. At the
default 1000 px viewport height the same sequence passes all functional checks, but the YZ pane
is at 1.10 % mismatch (limit 1 %): 81 of its 100 mismatching pixels lie in one pixel row, a
nearest-neighbour tie where pixel centres fall on a voxel border at the new camera offset, not a
rendering error. `test_box_annotation_browser.cjs` still passes.

## 11. Fold limit and 3D ray box (2026-11-23)

**Rule.** `BSPLINE_MAX_JACOBIAN_ENTRY = 0.25` (`newvolim-protocol`, one constant for UI and server;
`MAX_JACOBIAN_ENTRY` in `bspline_v1.py`). For each component and grid direction,
`|c_k+1 - c_k| / spacing <= 0.25`, with knots outside the grid counted as zero (the shader treats
them so). This bounds every Jacobian entry of D, so `||J||_2 <= 0.5` and `x -> x + D(x)` is
injective. `max_jacobian_entry()` is that bound; a unit test checks it against numerical
derivatives of random fields, inside and beyond the grid.

**Knot drag (UI).** The solved coefficient is clamped into the interval its four neighbours allow.
If the neighbours already violate the limit among themselves (a loaded grid), the interval is
empty and the midpoint of the violated bounds (smallest worst violation) is used. Only the edited
knot changes.

**`PUT .../layers/{layer}/deformation` (server).** The submitted grid is admitted by
`BSplineDisplacementV1::admit_edit`:
1. Violating neighbour pairs whose two coefficients are unchanged from the live field, or from the
   dataset sidecar, are kept. A loaded grid is never rewritten, and Undo can restore it.
2. If no other violation remains, the grid is accepted as sent.
3. Otherwise, if exactly one knot differs from the live field and every remaining violation
   involves it, that knot alone is clamped (the response carries the admitted grid).
4. Otherwise 400 `layer source error: the deformation could fold: component c differs by X um
   between knots ... (r of the s um knot spacing; the limit is 0.25). Only a single-knot edit is
   clamped automatically.`
A whole-grid pipeline upload that folds is therefore rejected, not silently altered. Restored
shared views and `reload` (Reset to file) bypass the rule and keep the stored grid.

Limit of the server rule: Undo back to a value that came from a shared view, not from the
sidecar, and that violates the limit is clamped like any single-knot edit.

**3D ray box (Palace).** `palace-frame` dilates each displaced source box along the field axes by
`B_axis = unit_scale * max_k |c_axis,k|` (Palace stores vectors z, y, x; field axes are x, y, z)
before placing its corners. This uses the same bound as the conservative 2D box planning.

**Acceptance.** Release build, `127.0.0.1:9877`, hardware ANGLE/Vulkan, DPR 1, `--height 985`
(earlier pane geometry). The data is a private copy of the 15b/16b pair plus `upperfold`, whose
sidecar has knot (3, 2) = (3000, -2600) um, fold bound 0.389:

| check | result |
|---|---|
| unit: protocol | 105 passed (new: Jacobian bound vs numerical derivative, clamp, admission, loaded-grid tolerance) |
| unit: UI `plane_warp` | 6 passed (new: fold-safe solve stops at the limit) |
| unit: `palace-frame` | new bound test passes; `expired_deadline_still_produces_a_complete_stable_volume_preview` fails with and without this change (pre-existing). In parallel, other GPU tests fail to create a Vulkan device on the shared GPU; single-threaded they pass |
| initial oracle (sidecar, bound 0.027) | 0.09 / 0.44 / 0.20 % (as before); card "fold bound 0.027" |
| small drag (`--drag-delta 5 -3 --expect-unclamped`) | one knot, bound 0.147, not clamped; 0.13 / 0.00 / 0.00 %; Undo / Zero / Reset / Undo / Undo exact (saved diff 0 um), pixels as in section 10 |
| default `--drag` (25, -15 px) | now clamped (it needs ~5.4 mm against a 2 mm limit); bound 0.250; panes vs saved grid 0.11 / 0.00 / 0.06 %; edit actions exact |
| `--clamp-test` (260, -170 px drag) | handle identical at 20 and 40 of 40 pointer steps (stops at the limit); card "knot (3, 2) clamped at the limit"; one knot changed by (-1915, +1933) um; saved bound 0.2500; panes vs saved grid 0.11 / 0.00 / 0.06 % |
| server rule | PUT with two knots +/-50 mm: 400 with the message above; PUT with one knot +50 mm: 200, knot clamped to 2061.8 um, bound 0.25 |
| exceeding sidecar (`upperfold`, `--expect-exceeds --drag --edit-actions`) | loaded unaltered (oracle vs file grid 0.14 / 0.00 / 0.92 %), card "fold bound 0.389 ... exceeds the fold limit (as loaded)"; dragging knot (3, 2) clamps only that knot (bound 0.250); Undo and Reset to file restore the file grid exactly (diff 0 um, same pixels) |
| 3D shifts (`bspline_3d_check.py --height 985`) | x1 -11.71, x2 -23.10, y1 -11.75 px, sidecar (+0.29, +0.17), origin error 1.7 px: identical to section 7 |
| 3D box-face clipping (`--clip-check`) | uniform D_x = 4000 um moves the leftmost tissue 2 mm past the box's left face. Branch build without dilation: 0.41 of the tissue beyond the face rendered (relative to whole-tissue coverage 0.47), with a straight cut at the face. Dilated: 0.91 (relative 1.02); measured shift -46.34 px vs -46.86 px expected |

`--clamp-test` flaked once: the first warped image timed out at 96.7 s and then passed on rerun.
At the default 1000 px height the 3D pane is 8 px taller and every shift scales by 425/417.

## 12. Viewer parity with the shared evaluation (2026-12-20)

The pipeline (fit, export, `zwarp` renders) and every CPU path of ROZT (planning, picking, knot
solving, `sample_voxel`) evaluate fields with `blockflow-bspline` in f64. Two GPU shaders
re-implement the same sum: the 2D WebGL2 warp fragment shader and the 3D Palace raycaster. They
differ from the shared evaluation in:

1. **Arithmetic: f32 instead of f64.** WebGL2 has no f64, and Palace's shader uses f32. With
   layer-physical coordinates up to about 30 000 um the f32 step is about 2 nm and the
   displacement error about 1e-5 um, i.e. below 1e-4 of a voxel (OPT 21 um, BLAZE 0.5-4 um). The
   only visible effect is a sample that lies within that distance of a voxel boundary flipping to
   the neighbour voxel under nearest sampling: isolated single pixels, not systematic. Emulating
   f64 (double-float pairs) would cost about 10x shader ALU for no visible gain: not proposed.
2. **Sampling: nearest voxel instead of linear.** The warp shader takes `floor(voxel)` and one
   `texelFetch` (as ROZT's undeformed 2D path does); `zwarp` renders like
   `scipy.ndimage.map_coordinates(order=1, mode='constant', cval=0)` (bilinear in-plane,
   trilinear with z). Both use the same voxel-centre geometry, so nearest = rounding the
   pipeline's continuous coordinate; images differ by sub-voxel interpolation, and at the tissue
   edge the pipeline blends towards 0 over the last half voxel while the viewer stops at the voxel
   border.
3. **Resolution: the viewer samples the pyramid level of the current zoom**, the pipeline its
   own pitch (level 0 or a chosen level). Display semantics, not a defect.

What a matching viewer needs (2), and its size:

* Shader: 8 `texelFetch` (or 4 in an XY pane on one z slice) with trilinear weights instead of
  one, done by hand because `R32UI` textures are not filterable; out-of-layer neighbours count
  as 0 (`cval=0`). About 30 lines in `plane_gl_warp.rs` and the same for the undeformed path.
* Box planning: a fragment then reads the voxel pair around its coordinate, which may lie in the
  neighbouring box. `plan_warp_boxes` / `crop_chunk_words` must add a one-voxel halo to every
  box (including the cropped normal axis), and the "sample exactly one box" rule becomes "the box
  whose interior holds `floor(voxel)`". About 100 lines plus the planner tests, and larger
  textures (a few percent).
* Cost: 8x texel fetches per fragment; the pre-pass already removes the field evaluation cost.
* Verification: the browser pixel oracle (`bspline_browser_acceptance.py`) would compare against
  a bilinear oracle instead of nearest.

Estimate: 1.5-2 days including the planner halo and browser re-acceptance; it also changes how
every undeformed layer looks unless restricted to the warp path, which needs a product decision.
Not implemented. (1) and (3) need nothing.

