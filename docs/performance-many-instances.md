# Interaction cost with many image instances (2026-11-24)

Question (user): how can ROZT stay fast as more disks are loaded, and where is the bottleneck for
rotating and panning after the initial load?

Setup: copy of the disk 14-17 pieces (`disk14_17_v2`, nine 3-axis/2-axis displaced pieces) on a
test server with production Palace caches (4 GiB CPU, 4 GiB GPU), headless Chromium on the same
host (NVIDIA Quadro RTX 5000, ANGLE/Vulkan), 1600x985, release builds. Views with N instances are
built from the user's 9-instance view (`sv_329ced1d...`) by taking its instances in order and
duplicating them beyond nine; "nofield" uses the same pieces without B-spline sidecars.
Tool: `scripts/bspline/perf_study.py` (2D via `pane_interaction_profile.py`; 3D orbit steps with the
server's own timing breakdown from the status line). Raw results:
`/big/henriksson/temp/rozt-bspline-main/r17/study` (2D) and `.../r17b/study` (3D).

## 3D (server-rendered, Palace ray march)

One orbit step = a 20 px drag in the 3D pane; "final" = the full-quality frame after release.

| instances | server render (final) | GPU ray march | client decode | delivery | release -> final |
|---|---|---|---|---|---|
| 1 | 46 ms | 4 ms | 10 ms | 1 ms | 163 ms |
| 3 | 166 ms | 6 ms | 15 ms | 2 ms | 353 ms |
| 5 | 124 ms | 8 ms | 16 ms | 3 ms | 292 ms |
| 9 | 164 ms | 14 ms | 19 ms | 3 ms | 406 ms |
| 16 | 259 ms | 20 ms | 20 ms | 18 ms | 474 ms |
| 32 | 502 ms | 31 ms | 45 ms | 25 ms | 1136 ms |
| 32, no fields | 230 ms | 26 ms | 22 ms | 17 ms | 486 ms |

- Server render time grows roughly linearly, ~15 ms per displaced instance (~7 ms without
  fields). The GPU ray march itself is small (4-31 ms); most of the server time is outside the
  march: brick requests and uploads for every source at the refined level, and the displaced
  ray box (each displaced source widens its box by its displacement bound).
- B-spline displacement doubles the 3D cost at 32 instances (502 vs 230 ms).
- After a drag the client waits a settle delay (110-450 ms, scaled by recent render times)
  before requesting the final frame; at 1-9 instances that delay is the largest part of
  release -> final. During the drag, 3-4 interactive preview frames arrive per 20 px step.
- Robustness: with a 1 GiB Palace GPU cache (the test-server default), 9+ displaced instances
  made Palace panic ("WriteHandle was not marked initialized" after cache exhaustion). The
  render worker thread then stays dead and every later 3D frame fails ("Palace Vulkan worker
  stopped") until the server restarts. Production (4 GiB) rendered 32 instances, but a larger
  organ view will hit the same wall.

## 2D panes (browser WebGL, per-pane warped tiles)

Frame gap p50 / p95 (ms) of the renderer; browser frame interval (rAF) p50/p95; main thread
script time during a 2 s pan.

| instances | zoom gap | pan gap | crosshair gap | pan rAF | pan script |
|---|---|---|---|---|---|
| 1 | 83 / 86 | 50 / 54 | 56 / 79 | 17 / 17 | 774 ms |
| 3 | 83 / 102 | 49 / 57 | 59 / 68 | 17 / 17 | 810 ms |
| 5 | 82 / 133 | 50 / 60 | 64 / 79 | 17 / 17 | 904 ms |
| 9 | 82 / 310 | 51 / 58 | 77 / 172 | 17 / 33 | 1197 ms |
| 16 | 99 / 720 | 58 / 75 | 101 / 287 | 17 / 50 | 1830 ms |
| 32 | no frames | no frames | no frames | 67 / 83 | 2602 ms |
| 32, no fields | 84 / 279 | 58 / 68 | 222 / 272 | 17 / 33 | 1352 ms |

- Up to ~9 instances pan stays at ~50 ms per frame; p95 and crosshair grow from 9 on; at 32
  displaced instances the main thread saturates (99.7 % busy) and no 2D frame is presented
  during the interaction.
- Per-instance client cost: ~60 ms of script per 2 s pan (~1.5 ms per instance per frame) with
  fields, ~18 ms without.
- GPU memory: the visible 2D scene of the 9-instance view needs ~750 MB of textures, nearly all
  3D warp boxes, uploaded as 32-bit words even for 16-bit sources.
- CPU breakdown of a 2 s drag at 16 instances (2.3 s sampled): raw-plane controller dispatch
  (per-move tile reconciliation, display keys, tile-vector clones, key comparisons) ~530 ms;
  WebGL render 365 ms (warp draws 150 ms); `planning_margin` recomputed for every layer on
  every move 109 ms; wasm-bindgen `command_export` constructor overhead ~260 ms; 3D re-requests
  triggered by the 2D crosshair drag 92 ms; knot-overlay effects ~150 ms.

## Bottlenecks

1. 3D robustness: Palace cache exhaustion panics and permanently kills the render worker.
2. 3D server time per frame, linear in instances; doubled by B-spline displacement.
3. 3D latency after a drag dominated by the settle delay at small N.
4. 2D main-thread work per pointer move grows per instance (tile reconciliation, keys,
   per-layer planning margins); saturates at ~32 displaced instances.
5. 2D GPU memory of warped tiles (750 MB for 9 instances), which is what broke the user's
   view on smaller budgets (fixed in a6693a2 by not failing the frame; see below).

## Suggestions (prioritised, with expected gains)

1. **Restart the Palace worker after a panic, and turn cache exhaustion into an error**
   (server native service + palace-core storage). Without it one oversized view disables 3D for
   every user until a restart. Also size `--palace-gpu-cache-bytes` with the expected instance
   count (1 GiB fails at 9 displaced pieces; 4 GiB handled 32). Gain: no 3D outages.
2. **Bake displacement for 3D at coarse LOD**: resample each displaced piece once into a
   displaced brick cache (or a per-instance displaced volume at the coarse levels used while
   interacting), invalidated by the field revision. Removes the per-sample B-spline evaluation
   and the widened ray boxes. Expected: 3D render at 32 instances ~500 -> ~230 ms (the no-field
   number), ~2x for every displaced view.
3. **Interaction LOD for 3D**: while the pointer is down, render previews at one coarser level
   and fewer refinement passes; shorten the settle delay when the last render was fast (e.g.
   60 ms when < 100 ms). Expected: release -> final at 9 instances ~400 -> ~250 ms; smoother
   previews at 16-32.
4. **Halve 2D warp texture memory**: upload 16-bit sources as R16UI (currently R32UI) and plan
   warp boxes with the displacement margin only along the axes that need it. Expected: ~750 ->
   ~350 MB for the 9-instance view, fewer uploads during pans, more headroom on small GPUs.
5. **Make 2D per-move work independent of instance count**: cache `planning_margin` per field
   revision (109 ms per 2 s drag at 16), restyle and reconcile tiles incrementally per layer
   instead of rebuilding tile vectors and keys on every pointer move (~530 ms), and do not
   re-request the 3D frame for every 2D crosshair move (debounce: 92 ms). Expected: script time
   per drag at 16 instances 1.8 s -> ~1.0 s (close to the 3-instance cost).
6. **Skip instances that do not intersect the pane**: an instance whose bounding box (plus
   displacement bound) misses the current cut contributes nothing to that 2D pane; skip it
   before planning and fetching. With disks stacked in z, most instances miss most XY cuts.
   Expected: XY pane cost scales with the instances at that depth, not the total.
7. **Fix the wasm-bindgen `command_export` constructor overhead** (rerunning `__wasm_call_ctors`
   and route registration on every JS<->wasm call, ~10 % of main-thread time in every drag):
   build the UI wasm as a reactor. Expected: ~10 % on every interaction, independent of N.
8. Larger, later: a merged multi-instance 3D source (one atlas or one composed volume per disk)
   so the ray march samples one volume instead of N; client-side 3D for many instances is not
   an option yet (the WebGPU renderer binds at most four layers).

Small fixes already made during this work (measured above): views up to 32 instances (38e5879,
palace f254653); per-layer warped completeness, O(log n) cache LRU, warp plan cache, stall
backoff, elastic visible-scene GPU admission and batched warp draws (3535c56); frames no longer
fail on small GPU budgets (a6693a2).

## Implemented after the study (measured gains)

Measurements below were taken while a CNN training job shared the GPU (83-99 % utilisation,
~5.4 GB), so absolute 3D times are higher than in the study tables above; each step compares
before and after under the same load.

### Step 1: Palace worker restart and cache sized by source count (palace 89dd325, 28accdf)

- A failed Palace resolve (live set larger than the cache: "made no progress for five seconds")
  is now an ordinary frame error. Its unfinished write handles are abandoned instead of
  panicking, and the native worker catches any remaining panic, discards the renderer and
  rebuilds it. `scripts/bspline/palace_recovery_check.py` orbits a large view, then a 1-instance
  view, and fails if the worker stopped.
- `--palace-gpu-cache-max-bytes` (0 = off): a scene with more sources than the base budget
  fits rebuilds the renderer with about 160 MiB per source, up to that ceiling (logged as
  "Palace GPU cache grows from X to Y MiB"). 9876 runs with a 4 GiB base and a 6 GiB ceiling.

| 1 GiB base cache | 16-instance orbit (finals / steps) | 1-instance orbit afterwards | worker |
|---|---|---|---|
| before (study run) | worker panicked at 9+ instances | every later frame: "Palace Vulkan worker stopped" | dead until restart |
| after, no growth | 0-1 / 4 (frame errors, 2 runs) | 4 / 4, 162 ms release -> final | alive, renderer rebuilt |
| after, ceiling 6 GiB | 4 / 4 (cache grew to 2.5 GiB) | 4 / 4 | alive |

3D orbit with a 1 GiB base and 6 GiB ceiling versus a fixed 4 GiB cache (same binary, same GPU
load); server render of the final frame, median:

| instances | 1 GiB base, growth | fixed 4 GiB | grown cache |
|---|---|---|---|
| 9 | 223 ms | 230 ms | 1.4 GiB |
| 16 | 396 ms | 364 ms | 2.5 GiB |
| 32 | 784 ms | 695 ms | 5 GiB |

Before this step the 1 GiB configuration rendered no 3D frame at 9 or more instances.
Growth costs one renderer rebuild (the first frame at the larger size re-uploads its bricks).

## Single-instance 2D profile (user report: "still surprised by poor 2D speed")

View `sv_29d89f80...` (piece 15b only, from the disk 14-17 build), served by a copy of the 9876
state on a test server, headless Chromium with the GPU, 1600x985. `pane_interaction_profile.py
--cpu-profile` samples the main thread during each interaction: zoom = 20 wheel steps, pan = a 2 s
drag with 40 pointer moves, crosshair = 24 slice steps. Two runs each, before (published UI
a6693a2) and after the fixes below; pane 0 (XY, the cut misses the tissue) and pane 1 (XZ).

| interaction | main-thread busy | script | input -> present p50 | frame gap p50 |
|---|---|---|---|---|
| pan, before | 780-850 ms | 650-720 ms | 18-20 ms | 49 ms |
| pan, after | 405-505 ms | 340-420 ms | 6-9 ms | 33 ms |
| zoom, before | 385-420 ms | 330-350 ms | 16-18 ms | 83 ms |
| zoom, after | 145-210 ms | 125-180 ms | 6-8 ms | 67 ms |
| crosshair, before | 520-680 ms | 450-600 ms | 21-24 ms | 55-59 ms |
| crosshair, after | 320-390 ms | 290-340 ms | 13-16 ms | 46-49 ms |

The frame gap during the scripted pan is bounded by the test's pointer rate (one move per
~50 ms of DevTools round trip); with a real 60-120 Hz mouse, the ~20 ms of main-thread work per
move before the fixes saturated the thread.

Where the time went per pan (before), and what was fixed:

1. **wasm constructors on every JS->wasm call, ~270 ms (a third of the pan).** The route
   registry (`inventory::submit!` in `newvolim-api-contracts`) gave the UI wasm link-time
   constructors, so wasm-bindgen wrapped every export (`command_export`) to re-run
   `__wasm_call_ctors` and every route registration on each call, including every externref
   allocation and timer callback. Browser builds never read that registry; it is now compiled
   only for native targets. Gain: ~270 ms per pan, ~140 ms per zoom, and the same share of
   every other interaction (independent of instance count).
2. **Annotation and Deform SVG overlays rebuilt on every camera move, ~200 ms.** Both overlays
   were rebuilt because their position (left/top) and content were computed in one reactive
   closure. Position is now a reactive style; content depends only on cut and pixel size
   (`ortho_components.rs`, `deformation.rs` knot overlay). The 3D box-handle effect
   (`BoxVolumeHandles`) no longer measures layout or clears its handles when there are no 3D
   boxes.
3. **Forced synchronous layout, 185 -> ~55 ms.** Every projection consumer called
   `getBoundingClientRect` on each camera change, after the overlays had mutated the DOM. The
   pane rect is now measured once per layout change (layout revision, a ResizeObserver on the
   pane, window resize).
4. **3D requests following the 2D crosshair, 45-60 ms.** The linked 3D view now follows a 2D
   drag at most every 120 ms with a trailing request, so it still ends on the final focus.

Remaining per-move costs after the fixes (pan, 40 moves): browser-internal work ("(program)",
style/layout/paint and profiler overhead) ~410 ms; forced layout ~50 ms
(`raw_plane_surface` reads `clientWidth` for the pane size on every camera change, ~26 ms; the
rest from other `getBoundingClientRect` readers); raw-plane controller dispatch ~50 ms (tile
vector clone, restyle and reproject of every retained tile per move); decoding 3D frames that
arrive during the pan (`createImageBitmap`, ~45 ms); the 3D orientation cube redrawn per move
(`gating_view::draw_cube`, ~22 ms). Candidates (not done): cache the pane size like the rect,
skip restyle when the display key is unchanged and reproject lazily, redraw the cube only on
camera change.

Time to full-resolution tiles (from the last input event to the last tile response; the tiles
are installed right after decoding):

| case | first request | last tile | notes |
|---|---|---|---|
| zoom 8 steps into a new region (server cache warm) | +110 ms | +250-330 ms | source plan 18 ms, then three chunk requests one after another (~125 ms) |
| long pan into a new region (server cache warm) | +145 ms | +270-1040 ms | 3 requests in flight, then 3 more; one slow server read dominated |
| same zoom, first touch after a server restart | | +2.4 s | server reading chunks from storage |
| pan/zoom/crosshair inside the loaded area | - | no requests | tiles already resident |

- The first request waits for a 75 ms quiet period plus planning (~110-145 ms in total).
- The chunk requests of a zoom are issued one after another rather than together: about 125 ms
  of round trips that could overlap.
- A cold server read is the largest single delay (~2 s); the server could prefetch the next
  pyramid level around the current view.
- Observed while testing: after restarting a server on the Teresa catalog, the view did not
  open for ~13 minutes (it stayed at "Image display state applied") although `/v1/datasets`
  already answered; not investigated further.

### Step 6: skip instances whose displaced extent misses the slice

Before planning a displaced instance's warp boxes for a pane, the pane plane is tested against
the instance's level-voxel box grown by its displacement bound (including the reach along the
slice normal); an instance the plane misses is skipped (no planning, no field resource, no
fetch).

With one bound for all components (the largest control magnitude, about 1.2-1.3 mm for these
fields) every piece of the closely stacked disk 14-17 build still reaches the XY cut, so nothing
was culled (7435272). The bound is now per displacement component, so the z reach comes from the
z controls only. 16-instance view, XY pane, 24 crosshair steps: warp planning 187 -> 55 ms. Whole
crosshair script time was unchanged within run-to-run noise (2059 vs 2134 ms, with a CNN
training job sharing the GPU), so planning is no longer the main crosshair cost at 16 instances.

The per-component bound first showed a ~1 % pixel-oracle mismatch in a side pane after knot
edits. It was not a stale bound: one seam row of pixels sampled the neighbouring voxel row. The
warp shader took each fragment's pane coordinate from the corners of the box quad covering it,
so changing box extents changed float32 rounding exactly at a voxel boundary. The fragment now
derives its pane coordinate from `gl_FragCoord` and the pane camera, which does not depend on
the box layout. With that change the full oracle passes, including the long-standing borderline
"select far pane:2" (1.03 % before).

Zooming 8 steps into a new region at 16 instances did not finish loading within 90 s in either
build (380-430 MB of chunks on the wire); that is the next 2D bottleneck for many instances
(warp boxes keep whole chunks in-plane).

### Small per-move leftovers (tried, not kept)

Caching the raw-plane pane size (ResizeObserver instead of `clientWidth` per camera change),
skipping the tile restyle when the display key is unchanged, and redrawing the slice cube only
on crosshair/layout changes (not on every presented 3D frame) were measured on the 1-instance
view: main-thread busy for a pan 418 -> 423 ms, crosshair 381 -> 381 ms. The forced layout moved
to the next reader (`getBoundingClientRect` 54 -> 69 ms) instead of disappearing, and the restyle
was already negligible. Not committed; removing the remaining forced layout needs all
per-move DOM reads to happen before the overlays write (one read phase per frame).

### Step 4: 16-bit warp textures

Warp boxes whose values fit in 16 bits (all of these uint16 sources) are kept as 16-bit words in
the CPU cache and uploaded as R16UI 3D textures (a core WebGL2 format; if a context refuses it,
the same values are uploaded as R32UI). 9-instance view, after loading to quiescence:

| | before | after |
|---|---|---|
| GPU texture high water | 747 MB | 375 MB |
| CPU decoded cache | 631 MB | 374 MB |
| texture upload bytes | 746 MB | 374 MB |
| load to quiescence | 18.4 s | 15.2 s |

### Slice sliders and pure pans (user report: XY "stuck" while dragging Y)

Reproduced on the 9-instance view by scrubbing the Y slider of the XZ pane (40 input events, one
per animation frame, `slider_profile.py` in the work notes). The XY pane did not re-plan or
re-fetch (one scene for the whole drag, no requests), but by design the crosshair is every
pane's centre, so XY and YZ re-centre on every Y step: each step was a pan of both panes and a
re-cut of XZ. Per step the main thread did:

- the panning panes' controller: copy every retained tile (twice), restyle and reproject them
  all, rebuild coverage sets (~400 ms per drag);
- XZ: a full 9-layer warp re-plan for every input event (~170-200 ms), including
  `planning_margin` re-scanning every control of every field (~80-110 ms);
- per-frame GL work: resolving each warp tile's volume and field by hashing its key, and
  re-scanning all warp tiles for missing fields.

Changes:

1. Pure pans (same cut and display key): retained tiles are shared (`Rc`), not copied, restyled or
   reprojected; the renderer only receives the new camera uniform. Tiles are reprojected only
   when they are presented as a scene again (a zoom or level change, a new cut, or acquisition
   after the pan settles).
2. A new cut plans at most once per animation frame: the request waits for the next frame and is
   dropped if a newer input superseded it.
3. `planning_margin` and the warp field resource are memoised per (instance, dataset,
   deformation revision).
4. The renderer resolves each pane's warp volumes and fields once per scene or resource change
   (a generation counter), not per frame.
5. The linked 3D view follows slider moves at most every 120 ms (as for 2D pans).
6. Fixed while testing: texture-array banks for plain 2D tiles were sized from the cache budget
   only, so once displaced instances' warp volumes had filled the budget (balanced profile, XZ
   zoomed to level 0) the undisplaced primary image was not uploaded and vanished from the pane.
   Banks for the visible scene now use the same visible-scene ceiling as warp volumes. This is
   what made per-component culling (5bc324b) fail the balanced check: its thinner boxes let XZ
   reach level 0 within the budget.

Y slider drag, 9-instance view (two runs each, before = c18e43a):

| | before | after |
|---|---|---|
| main-thread script | 1040-1150 ms | 630-750 ms |
| drag wall time (40 inputs) | 1.17-1.29 s | 0.75-0.88 s |
| XZ plan builds | 53 | 14 |
| warp planning | 170 ms | 0 ms during the drag |
| controller dispatch | 390-410 ms | 220-250 ms |

The X slider is the same (1080-1180 -> 610 ms script).

Still open (larger):
- Each warp box is its own draw with a full B-spline evaluation per covered fragment, and box
  quads overlap, so a re-centring pane costs ~576 draws and many redundant displacement
  evaluations per frame. Options: one displacement pre-pass per layer and pane into a
  float texture that the box draws sample, or packing boxes into a 3D atlas so a layer draws in
  one call.
- XZ shows fewer intermediate cuts during a fast scrub (planning is skipped for superseded
  frames); the final cut is always built.

### Displacement pre-pass and instanced warp boxes (3307e23, 80100b1, 580eaaa)

- **Pre-pass (A).** With `EXT_color_buffer_float`, each displaced layer evaluates its B-spline once
  per pane pixel into one layer of an RGBA32F array target (the same shader function at the same
  `gl_FragCoord` pixel centres), and its boxes read that with one `texelFetch` instead of 16-64
  B-spline taps per covered fragment. Without the extension the boxes evaluate the B-spline as
  before. The first version (3307e23) switched framebuffers per layer and reallocated the target
  per pane size, which stalled: renderer CPU for a 9-instance pan went 293 -> 901 ms. All of a pane's
  pre-passes now render in one framebuffer binding into one target shared by every pane.
- **Instanced boxes (B).** Plain tiles already used texture-array banks; warp boxes now use the
  3D equivalent: boxes of one exact shape and format share a bank texture (16 boxes stacked along
  z), and each run of one layer's boxes in one bank is a single instanced draw with per-instance
  attributes (quad, first voxel, slot). This replaces one draw and about 15 uniform calls per box.
  Exact shapes keep sampling identical; no padding.
- Limiting each layer's pre-pass to the union of its box quads was tried: computing the bounds
  per frame cost more CPU than it saved, so it was dropped.

9-instance view, two runs each (before = 58509fa):

| | before | after |
|---|---|---|
| renderer CPU per 2 s pan | 268-312 ms | 136-143 ms |
| warp draw CPU per 2 s pan | 256-296 ms | 112-118 ms |
| Y-slider drag script (40 inputs) | 696-825 ms | 606-721 ms |
| pan script total | 651-776 ms | 674-701 ms |
| pan input-to-present p50 | 8-9 ms | 11-13 ms |

The renderer's CPU halves. The whole-pan script time did not drop, because the remaining time is
outside the renderer (controller, overlays, browser work). Input-to-present rose by ~3 ms,
probably GPU time for the full-pane pre-passes. Full pixel oracle and balanced check: pass.

### Pre-pass on vs off (interleaved), and its default

Same build, `localStorage["rozt.warpPrepass"]` = on/off, runs interleaved on, off, on, off (4 each)
on the 9-instance view; medians:

| | pre-pass on | pre-pass off |
|---|---|---|
| Y-slider frame gap / input-to-present | 44.7 / 31.3 ms | 41.0 / 28.9 ms |
| Y-slider script | 738 ms | 718 ms |
| pan frame gap / input-to-present | 34.6 / 10.0 ms | 33.3 / 10.7 ms |
| zoom frame gap / input-to-present | 65.0 / 10.4 ms | 67.0 / 11.7 ms |
| crosshair frame gap / input-to-present | 54.0 / 17.9 ms | 51.0 / 17.1 ms |

The pre-pass does not win consistently (slightly better for zoom/pan latency, slightly worse
for the slider and crosshair), so it is off by default; `rozt.warpPrepass=on` enables it.

### Slow view open after a server restart (5e02316)

Seen on the test port (12:44-13:38) and once on 9876 (11:59-12:19) on 2026-11-24: after a
restart the page stayed at "Image display state applied" for 13-20 minutes. Not reproducible
later (10-16 s to mounted panes), but the mechanism was found: `GET /v1/datasets` resolved
every entry's publication version separately, and each call re-read and re-parsed
`dataset-versions.json` under the version store's mutex (1,566 parses, ~1.9 s per listing,
quadratic in catalog size) on an async runtime thread. With several clients listing the
catalog (tabs reconnecting after a restart, plus test tooling polling it), every request that
needs a version queued: a shared-view GET took 20.3 s behind 16 concurrent listings. The
listing now reads the versions once and runs on a blocking thread: listing 0.16 s, the same
shared-view GET 0.01 s. The per-entry lookup dates from 2026-11-02/03 (6590505, d434c59), not
from this round.

Server unit tests that fail independently of this work (checked with the change removed):
- `features::tests::feature_store_keeps_typed_collaborators_and_exact_child_dependencies`
  ("overlay service rebuilt a parent-module prelude"): introduced by aa15a89 (2026-11-13,
  "Add retained mesh annotations and surface editing"), found by `git bisect`.
- `features::segment_map_tests::*` (2) and 8 `annotation_store::tests::*` ("dataset contains no
  Zarr metadata to identify"): already failing at 1872e5a (2026-11-02); the commits before it in
  that refactor series do not compile their tests, so the bisect cannot go further back.
- `features::table_revision::tests::revision_tracks_table_content_not_only_metadata` is flaky
  (passes 2 of 3 runs): it rewrites a file with content of the same length immediately, and the
  revision cache is keyed on file length and modification time, which can be unchanged within
  the filesystem's timestamp granularity.

### Y-slider frame breakdown and next steps (not built)

9-instance view, Y slider scrubbed with one input per animation frame (40 inputs, 1.16 s), 31a4a3d:
- 29 frames presented, frame gap p50 32.8 ms, input-to-present p50 24 ms.
- Main thread 98 % busy (task time 1,145 ms): our JS 521 ms (~13 ms per input), style 19 ms,
  layout 35 ms, the remaining ~570 ms browser-internal (compositing, GPU-process IPC, GC). This
  sets the ~33 ms cadence.
- GPU (EXT_disjoint_timer_query): 0.02-0.3 ms per frame, not a limit.
- The XZ pane presented the starting cut in all 29 frames: no intermediate cut was shown during
  the scrub. No tile requests were made during the drag; the first new chunk requests went out
  ~1.4 s after it started, i.e. after the scrub ended.

Why small y steps do not need new data, and why XZ still froze:
- The client caches 3D chunks, not 2D cuts. Raw source chunks are kept whole in the shared block
  cache, keyed by level and chunk index. Per-cut data is derived from them on the client: warp
  boxes are cropped from cached chunk words (keyed by the cropped voxel box), and plain tiles are
  cut from chunk words (keyed by chunk and local cut). Displaced instances use the same raw
  chunks; the server does not reslice per cut for them. A y step inside chunk rows already
  fetched therefore needs no request, which matches the measurement: no requests during the drag.
- XZ froze because every acquisition for a new cut was cancelled before it finished. The
  request waits for the next animation frame (58509fa) and then builds asynchronously; with one
  slider input per frame, the next input supersedes it every time, so nothing completes until
  the scrub stops. This is a scheduling problem, not a cache miss.

Next steps:
1. Do not cancel an in-flight acquisition when a newer cut arrives during a scrub. Let it
   finish and present ("latest completed wins"), and start the newest cut after it. A scrub
   within cached chunks then shows intermediate cuts without any requests.
2. Investigate the raw `/chunks` latency: 0.1-1.2 s per response for the 9-instance view,
   measured before and after the drag (crossing into new chunk rows). Profile the server's
   chunk read and decode; a server-side cache of raw chunks for 2D (not the displaced-brick
   cache for 3D) may follow from that.

### 41-instance whole-organ view: `/chunks`, view open after restarts, scrub, 3D (2026-11-25)

View `sv_ba4c3254...` (whole-organ layout v2d, 41 instances of 23 datasets, 2×2 review). Every
instance is a full 688×800×648 u16 canvas at 80 µm with 3 channels and one piece in it; ~98 % of
the level-0 chunks (32×128×128) are absent on disk and read as fill.

**What one view load asks for.** Captured from a headless load on 9876: 413 `/chunks` replies
(level 0 only, 22 layers, mostly 16 chunks each) carrying 10.1 GB of u32 words (225 MB gzip:
the words are mostly zero), 5,604 chunk fetches of 4,313 distinct chunks, over 235 s of
continuous fetching. A reply took 0.34 s p50 / 0.59 s p90 in the browser (0.18 s to the
first byte, 0.13 s body). A larger `rozt.cacheProfile` did not help: the raw-chunk cache that
warp boxes draw from was fixed at 64 Mi words (256 MiB, 128 such chunks; see below).

**Where the server time went** (`/chunks` now reports `Server-Timing`; replay of the 413 recorded
bodies outside the browser, fresh view session, concurrency 6, gzip, test server on a copy of
the state):

| per reply, p50 | before (ad060c3) | read path only | after |
|---|---|---|---|
| queueing for a blocking thread | - | 0.0 ms | 0.0 ms |
| session lookup | - | 5 ms | 6 ms |
| request validation (`prepare`) | - | 128 ms | 0.0 ms |
| planning + byte admission | - | 1 ms | 0.8 ms |
| read (cache, reorder, widen, encode) | - | 20 ms | 19 ms |
| reply, first byte / complete | 331 / 349 ms | 161 / 176 ms | 35 / 54 ms |
| all 413 replies (wall) | 23.5 s | | 3.8 s (4.5 s cold) |

- Queueing was not the problem (blocking-pool wait 0.0 ms; the browser queued 1.6 ms p50).
- File read and decode were not the problem either: the decoded source cache missed often but
  the missing chunks are fill and the rest is in the page cache (cold vs warm read: 24.5 vs
  18.9 ms p50). A bigger server cache therefore changes little for this view.
- Before, per reply: validating the request called `layer_channels()`, which summarises every
  layer of the 41-instance scene (cloning B-spline fields, judging storage budgets): ~120 ms.
  Chunk planning and budgeting planned every layer, re-reading each layer's level metadata,
  several times per request. The per-voxel XYZ reorder (34 % of server CPU in a production
  profile), then a clone of every chunk's words and a per-word re-serialisation (~30 % in
  copies) followed.
- gzip of the u32 reply is the remaining body cost (~20 ms p50 per 16-chunk reply); browsers
  offer only gzip/deflate over plain http.

Changes (a41271b): validation reads one layer's channel count; planning and budgeting resolve
only the requested source channel; the reorder copies whole X rows (one copy for z,y,x storage);
the reply body is written from the cached native bytes (widened in place, no word vectors) and
the chunks of one request are read in parallel on the decode pool. New flag
`--source-cache-bytes` (default unchanged, 512 MiB) sizes the decoded source cache; 9876 now
runs with 8 GiB, and with `--palace-cpu-cache-bytes` 32 GiB (was 4 GiB); the GPU cache is
unchanged.

**Client chunk cache (7a50093).** All-fill chunks now share one allocation per (length, value)
and are charged 64 words, so the ~4,200 zero chunks of this view no longer evict each other and
the real chunks from the 256 MiB block cache.

**View open after a restart (54dc24a).** The snapshot restored at startup has no metadata
fingerprints, and the first catalog scan treated every missing fingerprint as a metadata change:
it evicted and version-bumped all ~1,570 datasets on every restart (test copy: 108,689 ->
110,285 for one dataset after one restart). Shared views pin the previous versions, so their
layer restore failed ("source revision changed", 409) and the page stayed at "Image display
state applied". This is the likely cause of the 13-20 minute stalls described above. Missing
old fingerprints now count as "not computed yet"; a restart of the test server kept every
version (next version 107,488 before and after), and the shared view opened without a 409.

**Scrub (0cab09d, 18a7dda, 6d0455d).** A new cut no longer cancels the acquisition in flight. A
newer cut of the same plane, level and viewport waits as the single pending request; the
in-flight acquisition finishes (including the fetches it needs: an undisplaced primary image
always needs server plane tiles for a new cut, so a cache-only build was never complete) and
presents, then the newest pending cut starts. An acquisition that stalls hands over instead of
retrying. Camera, level and display changes still cancel as before.

Y slider scrubbed one input per animation frame (711 -> 751) on the 9-instance view in XZ-only
layout, after loading settled, headless Chromium with SwiftShader at 800×500 (test server):

| | XZ cuts presented during the scrub | XZ plan builds during the scrub |
|---|---|---|
| before (31a4a3d UI) | 711 only; 751 ~1 s after the last input | 0 |
| after | 711, 712, 734, then 751 | 9 |

At 1600×985 SwiftShader needs ~1.4 s per frame and one acquisition spans ~20 frames (the build
yields between groups of 32 boxes), so only one intermediate cut (712) appeared, after the
scrub. With hardware rendering (33 ms frames in the earlier profile) an acquisition should take
well under a second; not measured here (see the test notes).

**Block (raw-chunk) cache sized by profile (4900d50).** Warped boxes and browser 3D share one
raw-chunk cache, which was fixed at 64 Mi words (256 MiB) for every `rozt.cacheProfile`; this
is why the large profile did not help. After loading the 41-instance view the XZ pane still
missed 818 of 2,904 warp boxes (2,086 were in the cache). The block budget is now: low
128 MiB, balanced and auto 256 MiB, auto on 8 GiB+ devices 384 MiB, large 768 MiB.

**3D stays at the coarse preview.** Not caused by the 2D load. Palace cannot resolve the final
frame: its live set for this scene exceeds the 4 GiB GPU cache. The 9876 log shows six
"Execution appears to be stuck" dumps with VRAM at 4.2-4.9 GiB of a 4.0 GiB budget, each followed
by a renderer rebuild; a test server logged "Palace executor made no progress for five seconds;
the live set may exceed its cache budget" for the 23-source render of this view. Growth to the
6 GiB ceiling never triggers because the rule budgets 160 MiB per source (23 × 160 MiB =
3.6 GiB < 4 GiB), and the card has ~0.7 GB free beside ~10 GB of training, so growth would fail
anyway. The client keeps showing the preview because every final frame fails. Not changed: the
GPU cache stays at 4 GiB until the training jobs free the card.

**On 9876 after the restart** (same headless load as the first capture, SwiftShader): the shared
view opened with no failed request (no 409) and the version counter stayed at 107,488. `/chunks`
first byte p50 30 ms / p90 60 ms (before: 180 / 250 ms; Server-Timing p50: session 3.5, admit
0.9, read 18 ms); 376 replies, 8.7 GB of words (before: 413, 10.1 GB). The load as a whole is
now bound by the software-rendered client (main thread busy), not by the server.

Test notes: browser runs used SwiftShader (`--disable-gpu`), because the shared GPU had no
memory left for a hardware WebGL context (`GL_OUT_OF_MEMORY`, context lost); the 2D timings
above are server-side and the replay does not involve a browser. `chunk_cache_serves_repeat_frames...`
in newvolim-portable fails at its first cache-statistics assertion, before any code touched here.

### Identity fields, occupancy and client hot spots (07efb52 .. f46e62b)

The v2d sidecars are all-zero B-spline fields; a sidecar-free copy (`sv_555d77b6...`, 23
instances) was still slow, so both views were measured (headless Chromium, SwiftShader, 9876).

Plain view `sv_555d77b6...` before (UI 6d0455d): 2,759 `source-chunks` requests (73 MB decoded,
2.3 MB on the wire), all at level 0; the last chunk arrived after 227 s with gaps of up to 5 s;
the main thread was busy 220 of 231 s (script 191 s). A CPU profile of that load:

| main-thread cost | time |
|---|---|
| `build_draw_batches`: a freshly built style key (cloning source identity strings) compared for every tile against every style | ~70 s |
| `progressive_raw_plane_tiles`: linear key search per tile | ~40 s |

Changes:
- `07efb52`: an all-zero field (bounded displacement < 1e-6 µm) renders through the plain 2D and
  3D paths; the field stays attached for editing.
- `3339600`: `/chunks` sends a uniform chunk as `[marker, count, value]` when the client asks.
- `d967325`: batches grouped in one pass, keyed merge, fetch passes of 256 chunks at 8 concurrent
  requests (were 64 at 4).
- `e3640d1`, `f46e62b`: chunk occupancy (stored-chunk bitset and bounds per layer and channel,
  from a listing of the array, only when absent chunks read as zero) in the source plan; 2D plain
  and warp planning skip absent chunks and cull instances whose stored chunks miss the visible
  slab; warp fetches centre-first across instances, 64 per pass.

After (9876, same harness):

| view | requests | bytes (decoded / wire) | last 2D chunk | 3D |
|---|---|---|---|---|
| v2d `sv_ba4c3254...`, before | 413 `/chunks` | 10.1 GB / 225 MB | 235 s | stays at preview |
| v2d, after | 65 `source-chunks` | 6.6 MB / 1.5 MB | 19 s (8 s warm on a test server) | final frame |
| plain `sv_555d77b6...`, before | 2,759 `source-chunks` | 73 MB / 2.3 MB | 227 s | |
| plain, after | | | renders; final 3D frame in 5.2 s server time | final frame |

Fixed afterwards: the first page load right after a server restart stayed at "Image display
state applied" with no panes. The catalogue's provisional (empty-fingerprint) authority is
upgraded by the first image descriptor to a new owner under the same catalogue key; the
workspace components were keyed on the key only and kept reading the provisional owner's
runtime, so the layout readiness set on the exact owner never showed. A debug build logged the
readiness on store 1620 while the workspace read store 922. The workspace now also depends on an
owner generation; a fresh test server opened the 41-instance view on the first load (last 2D
chunk at 9.9 s).

Palace (palace-dev `e6b3142` .. `1f71baa`: per-source constant-brick tables, byte-bounded feedback
rounds, LOD pressure, preview deadline) is committed but not deployed: on a CPU-Vulkan test
server the 23-source scene stalls with only 256 MiB of the 4 GiB cache allocated, so it is a
scheduling regression, being fixed. 9876 runs a build without those commits complete.

`chunk_cache_serves_repeat_frames_and_level_choice_skips_levels_that_cannot_fit` fails identically
at ad060c3 (worktree, release build), so it predates this work.

### Restore and source plan: level-source cache (7abad1e)

With fetching fast, opening the 23-instance view was bound by two server calls: layer restore
(2.4-7 s) and the full source plan (2.6-4.6 s). A profile showed `LocalOmeZarrSource::for_level`
(re-reading and statting each level's array metadata on the network filesystem) called for every
layer several times per plan, and for every level of every layer by each `layer_channels()`; the
restore calls `layer_channels()` inside per-image loops. Level sources are now cached per layer
root, level and source revision.

| view (9876 after restart, PID 3013233) | restore | full source plan | last 2D chunk |
|---|---|---|---|
| plain `sv_555d77b6...`, before | 3.6-7.0 s | 3.6-4.6 s | 9.2-14 s |
| plain, first open after restart | 0.64 s | 5.8 s (cold listing and metadata) | 8.8 s |
| v2d `sv_ba4c3254...`, test server, warm | 0.3 s | 0.15 s | 3.0 s |
| v2d, 9876 | 0.62 s | 0.38 s | 3.4 s |

9876 now runs a server built from newvolim `7abad1e` with palace-dev at `89dd325` (the last
Palace revision without the unfinished constant-brick work), from a separate worktree and target
directory. 3D reaches a final frame for the v2d view on a CPU-Vulkan test server with that build.

#### Deploy build recipe (while palace-dev main carries unfinished work)

9876 is built from a detached worktree pair so the main checkout's palace-dev can move on:

```
git worktree add --detach /big/henriksson/cargo-target/newvolim-deploy-src <newvolim commit>
(cd palace-dev && git worktree add --detach /big/henriksson/cargo-target/newvolim-deploy-src/palace-dev <palace commit>)
cd /big/henriksson/cargo-target/newvolim-deploy-src
CARGO_TARGET_DIR=/big/henriksson/cargo-target/newvolim-deploy cargo build --release -p newvolim-server
```

To move it, run `git -C <worktree> checkout --detach <commit>` in each worktree and rebuild.
Restart 9876 with the same arguments as `scripts/serve-teresa.sh` (plus
`--palace-gpu-cache-max-bytes 6442450944`), using the binary
`/big/henriksson/cargo-target/newvolim-deploy/release/newvolim-server` from the repository
directory. The UI is published as usual with `scripts/publish-teresa-ui.sh`. Current pair: newvolim
`7abad1e`, palace-dev `89dd325`.

### 3D: Palace constant-brick tables, bounded dispatches; content-addressed 2D GETs (deployed)

9876 restarted (PID 3170503) from newvolim `5e48126` with palace-dev `d2ba091`:
- palace-dev `e6b3142`, `f38799b`, `27e0053`, `1f71baa`: per-source constant-brick tables built
  from absent Zarr chunks (empty bricks are never requested or uploaded, rays jump over them),
  byte-bounded feedback rounds, LOD pressure instead of stall, a preview deadline, interactive
  previews no longer frozen as complete.
- palace-dev `f53ec61`, `d2ba091`: the first integration stalled because rays no longer stopped
  at the first empty brick and one dispatch marched the whole frame (5-12 s on CPU Vulkan); the
  executor called that "stuck" after 5 s and the teardown under running commands segfaulted.
  Now each ray marches a bounded number of samples per dispatch (adapted towards ~250 ms), the
  stuck limit is 120 s while command buffers are in flight, and teardown waits for device idle.
- newvolim `8e2e2e3`, `5e48126`: 2D plain tiles are fetched with a content-addressed GET
  (`/v1/datasets/{id}/content/{dataset-vN.metadata-hash}/source-chunks/...`, immutable, ETag).

3D on the 23-source v2d view, production GPU (headless client, `pan3d.py`):

| | first final after ready | preview during orbit | final after release |
|---|---|---|---|
| before (palace 89dd325) | 4.7 s (2.6 s render) | 170-550 ms | never (60 s) |
| after | 1.1 s | 45-87 ms | 1.3 s (779 ms render) |

2D, both views: 65 content GETs, last chunk at 4.5 s on the first open after the restart.

### Plane-thick sub-box fetches for the warp path (rejected, not merged)

The code was on branch `plane-thick-subbox`, deleted 2026-12-05; it is kept in the bundle
`/husky/henriksson/for_imaging_ulf_stitch/repo_backups/2026-12-05/rozt-deleted-branches.bundle`.
Verdict: fewer bytes on a first load, but slicing afterwards needs far more requests than whole chunks.

`/chunks` (`SceneChunksRequest`) gained an optional `subBoxes` list: empty (whole chunks, what
older clients send), or per chunk `null` or a chunk-local voxel box `[x0, y0, z0, x1, y1, z1)`.
The server still decodes and caches whole chunks; the reply carries only the box's words (X
fastest), keeps uniform-record compaction, and byte admission charges the box sizes for the
response. The warp path asks, per chunk, for its warp box grown by 8 voxels and aligned to 16 on
every axis the box does not span (the whole chunk when that is half the chunk or more), caches
it in the block cache under a key that includes the box, and crops warp boxes from a resident
whole chunk first, else from the sub-box. `localStorage["rozt.warpSubBoxes"]` = `off` / `on` /
`adaptive` (default adaptive: sub-boxes until a plane's cut has changed twice within 30 s, then
whole chunks).

9-instance deformed view `sv_329ced1d...`, XZ-only layout, test server on CPU Vulkan, headless
Chromium with SwiftShader; `off` and `on` from the same build, loads interleaved:

| first load (warm server) | `/chunks` requests | decoded / wire | last `/chunks` reply |
|---|---|---|---|
| main (`349da87`) | 13 | 206.5 / 51.1 MB | 5.6 s |
| `off` (4 runs) | 13 | 206.5 / 51.1 MB | 4.4-5.4 s (median 4.6) |
| `on` = `adaptive` (4 runs) | 13 | 71.9 / 19.9 MB | 3.4-3.7 s (median 3.45) |

Only ~2.9× fewer bytes, not 128×: the warp boxes are 16-32 voxels thick along y (the
displacement bound in 64 µm quanta), and margin plus alignment make the fetched slab 32-48 of
the chunk's 128 rows.

Y-slider scrub, 40 inputs (711 -> 751) in the XZ pane, after the load settled:

| scrub | `/chunks` requests | decoded MB | XZ cuts presented |
|---|---|---|---|
| main / `off` (4 runs) | 0 | 0 | 5 |
| `on` (2 runs) | 28 | 124.6 | 4 |
| `adaptive`, 4 s window (1 run) | 27 | 102.7 | 4 |
| `adaptive`, 30 s window (2 runs) | 14 | 206.5 (whole chunks) | 4 |

Whole chunks cover ±64 rows around the cut, so this scrub needs no request at all; sub-boxes
are refetched about every 16 cuts. Load plus scrub: whole chunks 206 MB in 13 requests, `on`
197 MB in 41, `adaptive` 278 MB in 27. Sub-boxes win a load that is not followed by slicing
(65 % fewer bytes, ~1.1 s sooner on this host); a scrub pays for the chunks again. A 4 s scrub
window fell back to sub-boxes mid-scrub because slow passes see few cut changes. Pixels: the XZ
pane after load is identical between `off` and `on` (screenshot difference 0).

## Views beyond 64 instances (2026-12-10)

Whole-organ OPT views place one instance per piece (H2457 76, H2442 82). The 64 bound was partly
validation (`MAX_IMAGE_INSTANCES`, `MAX_VOLUME_SCENE_INSTANCES`, `MAX_VOLUME_SCENE_SOURCES`,
`MAX_ENABLED_IMAGE_CHANNELS`, now 256) and partly a real GPU resource: Palace's multi-channel
raycaster kept NUM_CHANNELS-sized per-ray arrays (two chunk-sample states and a colour per
channel, ~4 KiB of local memory per thread at 64) and a previous-scalar buffer of one float per
pixel and channel (~1.6 GB at 256 channels for a 1600x1000 frame). palace-dev `0498e34` composes
channels as it samples them, keeps 16 direct-mapped sample-state slots, restricts every sample to
a per-ray bit set of the channels whose (dilated) source box the remaining ray can still reach,
and tabulates the LOD footprint and step per level once per ray. Bricks are only requested by
samples inside a source, so instances out of view cost no fetch. 2D panes already cull instances
per pane by displaced extent and chunk occupancy. `scripts/test_many_instances_browser.cjs`
checks that a many-instance view restores, lists every layer and draws all panes;
`scripts/make_many_instances_view.py` grows a view to N instances for it.
