# Retained 2D renderer acceptance ledger

This ledger turns the gates in `docs/design/RETAINED_2D_RENDERER_REDESIGN.md` into evidence requirements. A
gate is complete only when the named artifact exists and its assertions pass against a release UI
build in a hardware-accelerated browser. Unit tests prove reducer invariants; they do not substitute
for browser evidence.

## Current implementation evidence

| Area | Current evidence | Status |
| --- | --- | --- |
| Fixed backing policy | `PlaneGlWorkspaceCanvas` owns one DPR-sized workspace backing store and resizes only when the workspace layout/DPR extent changes. | Implemented. The maintained DPR 1/2 matrix asserts exact backing extents and zero warm resizes. |
| Typed Rust renderer | `plane_gl_renderer.rs` owns WebGL programs, textures, uniforms, pane IDs and typed `RawTextureKey`s. The JavaScript renderer was removed. | Implemented for intensity and label passes. |
| Scheduling | One workspace RAF coordinator snapshots all registered pane anchors, admits bounded uploads, and renders dirty panes. Camera commands mutate retained state and schedule rather than drawing directly. | Implemented. The final hardware matrix records 0.5–0.7 ms warm camera CPU p95 and 21.5–26.9 ms input-to-present p95. |
| GPU admission | `texStorage2D`/`texSubImage2D`, a byte/count upload budget, typed deduplication, LRU eviction, upload fences and timer-query telemetry exist. Per-context key history records every reupload and requires a preceding eviction; context reconstruction starts a new residency epoch. | Implemented and exercised on hardware. Automatic context reconstruction, bounded high-water marks, fences/timer queries and balanced reupload accounting pass. |
| Semantic replacement | The raw-plane controller retains an admitted front while incompatible content builds. Different cuts/time/source replace atomically; only a same-cut coarse/fine scene may refine progressively. | Implemented. Every retained pane carries an explicit source/publication/revision/plane/time/cut/level tag. The harness injects one 503, pauses only its matching chunk retry, proves the old pixels and tag stay admitted, then releases and proves the requested tag commits. |
| Pyramid hysteresis | `plane_tile_level_hysteretic` preserves the admitted intensity level near a boundary; labels select the corresponding normalized resolution from that admitted level. | Implemented with release unit and browser coverage. The harness observes a real L7→L5 request while the pane stays nonblank; cached reverse replacement is asserted from the browser-visible scene tag rather than inferred from network traffic. |
| Atomic layout | `WorkspaceSurfaceLayout::from_measured` is the sole typed authority for revision, pane rectangle, visibility and backend. WebGL2, server-frame and WebGPU surfaces consume the same RAF-published snapshot. | Implemented with pure layout coverage and maintained mixed-layout DPR assertions. |
| Shared compositor | `PlaneGlWorkspace` owns one WebGL2 canvas/context, texture cache, upload queue and RAF scheduler; `PlaneGlSurface` registers typed pane IDs rendered with viewport/scissor. | Implemented. The maintained DPR 1/2 single and mixed server-3D cases assert one shared canvas, nonblank clipped panes, context recovery, and zero warm context creation. |
| Retained overlays | Immutable label IDs, compact label-presentation lookups, measurement objects and tracks are retained WebGL resources under the pane camera. | Implemented for labels and high-volume objects/tracks. The superseded Canvas2D object/track renderer is removed. The Aftab tracking fixture records retained segment primitives separately from object points and passes (`/tmp/retained-2d-track-focused.json`). Small interactive annotation/SAM editing geometry remains DOM/SVG/Canvas by design pending a measured need. |
| Hybrid decoded resources | `StoredBlockId`, `PlaneFragmentId` and `DecodedResource` make full-block and plane-fragment identity explicit; `RawChunkKey` is an alias rather than a parallel identity. | Implemented in the production plane loader: a resident full block can derive exact XY/XZ/YZ fragments without a fetch claim, and fragments remain in the shared bounded authority-keyed cache. Cross-tab full-block pooling remains a follow-up; fragment caches are already shared. |
| Transport copies | RZC1 diagnostics report decode duration and exact known browser-to-WASM and typed-scalar copy bytes. | Instrumented and measured in the release browser. Replies below 1 MiB decode synchronously; larger replies transfer their original `ArrayBuffer` to the worker. |
| Workers | A bounded typed Rust/WASM decode worker handles large RZC1 replies with one request in flight; small replies remain synchronous. The mechanical JavaScript bootstrap does not interpret protocol fields. | Complete. Worker-enabled and disabled runs produce identical initial/recovered hashes and semantic tags; enabled records three worker decodes while disabled records zero. |
| Telemetry | Context/GPU identity, max viewport, layout/upload/submit CPU, input-to-present, draw, texture hit/miss/upload/eviction/resize, explained/unexplained per-context reuploads, GPU timer, upload fences, transport/decode, plan builds, descriptor allocation, retained-overlay bytes/primitives, explicit semantic scenes, aggregate GPU high-water and shared decoded CPU-cache usage are reported. | Implemented and captured for the complete hardware, throttled, context-loss, multi-tab, overlay-heavy and browser-WebGPU cases. |

## Required browser artifacts

Produce one JSON artifact per matrix case. Each artifact must include build revision, browser/GPU,
DPR, layout, dataset, interaction script, request log, renderer diagnostics before/after, frame
samples and pixel/canvas assertions. Keep raw samples; summaries alone cannot explain regressions.

The minimum matrix is:

1. DPR 1 and 2, single XY: `2079_R1`.
2. DPR 1 and 2, XY/XZ/YZ plus server 3D: `bjorn-2466-center`.
3. The same orthogonal layout with browser WebGPU 3D where a hardware adapter is available.
4. A pyramid dataset crossing a level boundary in both directions.
5. A label-heavy dataset and an object/track-heavy dataset with overlays visible.
6. Two image tabs, tab hide/show, and a warm remote/throttled connection.
7. Forced WebGL context loss/restore followed by repaint from the decoded CPU cache.
8. One transient source-chunk failure and one deliberately slow refinement while the prior front
   remains pixel-stable.

The browser harness must assert all ten gates directly:

- Warm pan, zoom and LUT sequences add zero source requests, texture uploads, context creations and
  canvas resizes. They also add zero tile-plan rebuild/allocation counts once those counters exist.
- Warm camera CPU p95 is below 2 ms and input-to-present p95 is below two display intervals.
- Pixel probes never observe an empty front during missing/slow/failed refinement.
- Upload count per immutable resident resource is one; every reupload has an intervening recorded
  eviction or context loss.
- Display-only changes transfer zero scientific bytes.
- Cut/time/source/level generation tags in every presented pass are mutually compatible.
- Empty overlays retain a 1x1/absent backing allocation and record zero full-pane clears.
- If workers are justified and enabled, worker-on/off fixture pixels and identities are equal.
- CPU/GPU high-water marks remain within their declared budgets throughout multi-tab stress.

## Commands and harness gaps

Use release profiles only:

```text
cargo test --release -p newvolim-ui plane_renderer_model --lib
cargo test --release -p newvolim-ui pyramid_level_hysteresis_prevents_boundary_thrashing --lib
cargo test --release -p newvolim-ui surface_layout --lib
cargo check --release -p newvolim-ui --target wasm32-unknown-unknown --features full
scripts/build-ui-release.sh
```

`scripts/browser_fetch_regression.py` remains the focused source-retry oracle.
`scripts/retained_2d_acceptance.py` is the maintained CDP matrix harness. It:

- confirms a hardware renderer via `WEBGL_debug_renderer_info` and rejects SwiftShader for timing;
- runs deterministic pointer/wheel/LUT/cut/tab scripts at forced DPR 1 and 2;
- captures renderer diagnostics and source requests before and after each phase;
- samples compositor pixels per pane and forces `WEBGL_lose_context` loss/restore;
- supports network latency/throttling and writes the JSON artifacts described above.
- drives `2079_R1` across an observed source-request pyramid boundary and samples every pane
  around replacement;
- establishes a warm `bjorn-2466-center` XY front, arms the existing one-shot CDP 503 injection,
  changes the cut, and requires the old front's visual probe to remain stable and nonblank while
  the matching retry is observed.

Run the correctness matrix (software rendering is allowed, but timings are explicitly marked
ineligible):

```text
python3 scripts/retained_2d_acceptance.py \
  --report retained-2d-acceptance.json
```

Run authoritative timing on a hardware-accelerated browser:

```text
python3 scripts/retained_2d_acceptance.py \
  --require-hardware \
  --latency-ms 80 \
  --report retained-2d-acceptance-hardware.json
```

The maintained correctness matrix passed on 2026-11-04 at DPR 1 and 2 for `2079_R1` and
`bjorn-2466-center` (`/tmp/retained-2d-final-matrix.json`). It asserts one shared canvas, exact DPR
backing sizes, nonuniform pixels for every 2D pane, zero warm fetch/upload/copy/eviction/resize/
scene-install/plan work, bounded CPU/GPU memory, typed semantic compatibility, forward and cached
reverse pyramid replacement, deterministic source-chunk failure and delayed-retry retention,
display-only LUT updates, retained label/object resources, context reconstruction, and two-tab
hide/show with zero source requests on the warm return. The tab case also caught and drove fixes
for unbounded stream retirement and component effects surviving their exact tab owner.
The same feature-heavy case passes with 80 ms latency enabled for the warm navigation/LUT phase
(`/tmp/retained-2d-throttled-final.json`): source requests, uploads, plan builds, descriptor
allocations, unexplained reuploads, and legacy overlay clears all remain zero.

The final integrated ANGLE/Vulkan hardware matrix passed on this host's Quadro RTX 5000 at DPR 1
and 2 (`/tmp/retained-2d-hardware-final-complete.json`). It covers single XY, orthogonal panes with
server 3D, track-heavy overlays, the Nedal PCA analysis inspector, and browser WebGPU 3D selected
through the public UI. The orthogonal case retains 384 instances in 24–25 instanced draws and now
records 0.6–0.7 ms warm camera CPU p95. Browser WebGPU reaches the typed `Presented` state in the
same atomic layout.

The final 80 ms latency run (`/tmp/retained-2d-hardware-final-throttled.json`) records zero warm
source requests, uploads, plan builds and descriptor allocations, with 0.6 ms camera CPU p95 and
27.4 ms input-to-present p95. Worker-enabled results in the complete matrix and the explicitly
disabled run (`/tmp/retained-2d-hardware-final-worker-off.json`) have identical initial and recovered
pixel hashes and identical semantic tags; the enabled track case sends three large replies to the
worker and the disabled case sends none.

## First open versus relayout (2026-12-06)

`scripts/first_open_check.cjs VIEW_URL OUT_DIR` opens a view and captures the shared 2D canvas once
neither it nor the page's source requests have changed for six seconds. It then compares that first
picture with the picture after (1) a momentary collapse of the pane area plus a window `resize`
event, (2) a real window resize and back, and (3) a return to the tab after the same view was opened
in a second tab. Any differing pixel (channel difference above 12) or failed source request fails.
On the h2760 views `sv_48702b884dac4820ae6a082c5e8776b0` (41 placed instances, two XY panes, XZ/YZ)
and `sv_9d6da78e4220455a887ebb75db111055` (XZ/YZ mean slabs), the earlier build differed by
39k–118k pixels in every comparison; the fixed build differs by none. The causes were:

- an acquisition planned while a pane was collapsed to 1x1 (coarsest level) completed after the
  next render had already found the retained front sufficient, replaced that front and stayed;
- a replacement pane component inherited the previous component's camera in the stable pane;
- a frame drawn right after a staged-scene promotion used the controller's measured pane size
  instead of the layout rectangle (one pixel apart), so a mere redraw changed the pixels;
- rotated (resliced) instances were drawn all-or-nothing and their block loading was counted as a
  stall, so XZ/YZ panes stayed without them for about 30 s.

The matrix harness now keeps the `debug` URL flag (the diagnostics pane command is a debug tool and
the viewer rewrites its URL while loading). With hardware Chrome (`--chromium-arg=--use-angle=vulkan`
etc.), the fixed and previous UI bundles produce identical problem lists on 2079_R1, bjorn-2466-center,
the Aftab track case and the browser-WebGPU case (the track case passes; the pyramid, fault and WebGPU
drivers fail identically on both because the harness still watches `/portable/source-chunks` while
the client reads content-addressed `source-chunks` GETs, and finds no public WebGPU control).

## Rotated-pane fill and the pyramid, fault and WebGPU drivers (2026-12-06)

Rotated (resliced) layers fetched at most 16 source blocks per acquisition pass. On the h2760 view
`sv_48702b884dac4820ae6a082c5e8776b0` (41 placed instances) the XZ and YZ panes needed about 60
sequential passes: last pixel change at 27–31 s (old UI, three runs). A pass now fetches up to the
controller's bulk batch, bounded by a quarter of the shared block cache, and `/portable/chunks`
requests are split under the server's 64 MiB per-request budget (a count-only split was answered
with 400). Same server, warm source cache, release build, Chrome 104 with ANGLE/Vulkan on an NVIDIA
Quadro RTX 5000: last change 14–16 s, 95 % of final pane pixels at ~12 s, 2198 blocks fetched as
before, final canvas identical to the old UI (0 px), `first_open_check.cjs` 0 px in all three
comparisons. The remaining time is server throughput (~4.4 GB of level-0 blocks); a half-cache share
gave ~12 s but saturated the server's 512 MiB concurrent source admission (429s).

The pyramid and fault drivers now recognise both source-plane routes (the content-addressed
`GET .../content/{revision}/source-chunks/...` and the session `POST .../portable/source-chunks`),
read plane, cut, level and timepoint from the GET path, and compare the content revision instead of
publication/source revision. The WebGPU driver selects WebGPU in the View ribbon's "3D renderer"
select and re-baselines the warm-camera counters after the switch. With Chrome for Testing 147
(`--use-angle=vulkan --enable-features=Vulkan --ignore-gpu-blocklist --enable-unsafe-webgpu
--disable-vulkan-surface --enable-gpu`, which grants the NVIDIA WebGPU adapter in headless mode),
`single-xy` (pyramid crossed level 7→5), `orthogonal-server-3d` (503 injected and retried) and
`browser-webgpu-3d` (Presented) pass at DPR 1. The WebGPU case also needed a palace-dev shader fix:
current Tint rejects `bitcast<f32>(0x7f800000u)` as a constant-evaluated infinity. Chrome 104
(`/usr/bin/google-chrome`) has no usable WebGPU.
