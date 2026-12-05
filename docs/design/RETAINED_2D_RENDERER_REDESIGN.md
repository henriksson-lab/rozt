# Retained 2D renderer redesign

Status: implementation plan; active thread goal set 2026-11-03.

This document is the corrective implementation plan for the WebGL2 part of
`docs/plans/CLIENT_RENDERING_TRANSPORT_AND_CACHE_PLAN.md`. It does not replace that document's typed-source,
revision-authority, or cache-correctness requirements. It corrects assumptions which the current
implementation does not yet satisfy.

## Why redesign instead of tuning the current loop

The current renderer has the right external direction—typed scalar fragments, client-side LUTs,
explicit CPU caches, and WebGL2—but it is still an immediate-mode adapter:

- every visible pane creates its own WebGL context and private GPU texture map;
- every camera update clones/reprojects tile descriptions in Rust, allocates JavaScript objects,
  crosses the WASM/JavaScript boundary per property, and redraws all quads;
- an absent GPU key creates storage and uploads with `texImage2D` in the draw loop;
- GPU keys are formatted Rust `Debug` strings rather than typed/interned identities;
- canvas size, cache reconciliation, pyramid selection, loading, upload, and presentation are too
  closely coupled;
- the decoded CPU cache is shared, but its entries are plane/cut fragments. It does not generally
  let XY, XZ, YZ, and browser 3D reuse one decoded 3D client block;
- Canvas2D overlays can redraw and clear a full high-DPI backing buffer even when they contain no
  visible content;
- the current CSS-resolution-while-moving/native-resolution-when-settled workaround changes the
  backing extent during interaction. It treats a symptom and can perturb pyramid choice and
  presentation state.

Four million framebuffer pixels and a few textured quads should not be intrinsically slow on a
working GPU. The redesign therefore starts with real GPU/upload telemetry and establishes a
zero-network, zero-upload, zero-allocation camera path instead of assuming framebuffer fill is the
root cause.

## Non-negotiable invariants

1. A warm pan, zoom, or LUT change performs no fetch, decode, texture allocation, texture upload,
   tile-plan rebuild, or per-tile JavaScript allocation.
2. Camera input changes a typed camera state and at most one scheduled frame. Rendering uses a
   stable canvas backing size; camera motion never resizes a canvas.
3. The last semantically correct plane remains visible until replacement coverage for a new cut,
   timepoint, source revision, or level is admitted. Missing work never clears it.
4. Pyramid changes use hysteresis. The old level remains visible until the new level has a defined
   coverage threshold; a camera must not oscillate between levels.
5. A GPU-resident key denotes one immutable scalar payload. Display settings are uniforms and are
   absent from that identity.
6. Stale work may populate immutable CPU/GPU caches but cannot mutate a current pane scene.
7. Upload and decode have bounded queues and budgets. A burst of completed work cannot monopolize
   the UI thread or GPU command stream.
8. All state transitions and worker messages are typed Rust contracts. JavaScript, if retained at
   a browser boundary, forwards buffers and calls only mechanical bindings.
9. Correctness does not rely on the browser HTTP cache, compositor retention, timing, or response
   order.
10. The renderer exposes enough counters to prove these invariants in a real browser.

## First: obtain trustworthy evidence

The earlier `0.3 ms` number measured only entry into the JavaScript WebGL function. WebGL command
submission is asynchronous and that number excluded Rust/WASM planning, object conversion, driver
queueing, upload completion, rasterization, overlay work, and browser compositing. Headless Chrome
may also use software rendering, so it is useful for correctness but not sufficient for GPU
performance conclusions.

Add a renderer diagnostics snapshot and an optional copyable diagnostics panel containing:

- browser, device-pixel ratio, CSS extent, backing extent, context creation/loss count;
- animation-frame interval and input-to-present latency percentiles;
- Rust/WASM plan, scene-update, and presentation CPU time;
- draw calls, visible tile instances, JavaScript/WASM boundary calls and allocations;
- texture creates, `texImage2D`/`texSubImage2D` calls, upload bytes, cache hits, evictions, and
  reuploads per frame;
- source requests, response bytes, decode time, decoded-cache hits, and queued work;
- GPU timer-query duration where `EXT_disjoint_timer_query_webgl2` is available;
- fence completion latency and outstanding upload bytes where sync objects are available;
- Canvas2D overlay clear/draw time until those overlays migrate.

Instrument the existing renderer before replacing it. A warm navigation trace must answer whether
textures are unexpectedly re-keyed, evicted, uploaded, or contexts/canvases recreated. Keep the
instrumentation in the new renderer as bounded counters, not console spam.

## Target model

### Typed retained renderer

Introduce a Rust-owned renderer service with an explicit command API. The illustrative contract is:

```rust
enum PlaneRendererCommand {
    SetLayout(LayoutRevision, Vec<PaneRect>),
    SetScene(PaneId, PlaneSceneRevision, Arc<PlaneScene>),
    SetCamera(PaneId, Camera2d),
    SetDisplay(PaneId, DisplayUniforms),
    AdmitTile(TileResourceId, DecodedTile),
    RetirePane(PaneId),
    ContextLost,
}
```

`PlaneScene` contains immutable tile instances and semantic authority. `Camera2d` and display
uniforms are small mutable values. `TileResourceId` is a typed/interned identity, never a formatted
debug string. Commands reduce into one renderer state; only the renderer may create, evict, upload,
or draw GPU resources.

Use typed `web-sys` WebGL2 bindings from Rust for renderer state and commands. A small JavaScript
boundary is acceptable only for a browser facility not adequately exposed by `web-sys`; scientific
identity, cache policy, scheduling, and scene state must not live there.

### One frame scheduler

One `requestAnimationFrame` scheduler owns all visible 2D panes in a workspace. Multiple reactive
effects may mark state dirty, but they cannot draw independently. At a frame:

1. apply the newest camera/display commands;
2. admit a bounded amount of already-decoded upload work;
3. render every dirty pane once;
4. publish telemetry and schedule another frame only if work remains.

Pointer events coalesce naturally to the latest camera. A cached camera update never awaits cache
reconciliation or transport.

### Stable GPU scene

Create texture storage once (`texStorage2D` where suitable) and update it with `texSubImage2D`.
Keep geometry buffers and programs persistent. Camera movement changes a matrix uniform; tile
instances remain retained. LUT, inversion, opacity, and channel color change uniform state only.

Uploads are not performed implicitly inside `draw`. An upload queue owns explicit states:

```text
CPU ready -> queued -> storage admitted -> uploading -> GPU resident
                                      \-> rejected/evicted
```

The first implementation uses a conservative byte/count budget per frame. It then evaluates
pixel-unpack buffers and fences on measured evidence. Multiple decoder completions may enqueue
work, but cannot trigger an unbounded upload burst.

### Context ownership and pane sharing

Use one retained WebGL2 context and one workspace-sized canvas for every compatible 2D pane in a
viewer workspace. Each pane is a typed viewport/scissor rectangle with its own camera and semantic
front/building scene. DOM pane elements remain the input and chrome surfaces; their measured
rectangles are published atomically to the compositor. The canvas is not a replacement for the DOM
layout and does not infer layout independently.

#### Evaluated alternatives and decision

This boundary was selected after comparing three designs; it is not based on an assumption that
fewer canvases are intrinsically faster.

| Design | Advantages | Costs / correctness risks | Decision |
| --- | --- | --- | --- |
| One WebGL2 canvas and context per 2D pane | Natural DOM stacking, pane-sized backing buffers, and context loss isolated to one pane. | WebGL contexts cannot share textures, buffers, or programs. The same resource may be uploaded more than once, upload budgets and eviction decisions diverge, several RAF producers compete, and the browser must composite several GPU surfaces. | Rejected for the production path. It recreates independent cache and scheduling authorities. |
| One workspace WebGL2 compositor for compatible 2D panes | One scheduler, program set, texture cache, upload queue, and GPU budget; exact clipping through viewport/scissor; duplicate 2D resources can be resident once. | Context loss affects all 2D panes; pane rectangles must be published atomically; a mixed 2D/3D layout allocates a transparent backing region behind the 3D pane; the full workspace must fit `MAX_VIEWPORT_DIMS`. | Selected. These costs have bounded, testable mitigations and do not split scientific state authority. |
| One canvas for both 2D and 3D | In principle, one browser-composited GPU surface. | The browser 3D renderer uses WebGPU, and WebGL2 and WebGPU cannot render through one canvas/context. Combining them requires GPU/CPU copying or rewriting both renderers against one API. Server-frame uploads would also compete with scientific tile uploads. | Rejected. Keep the rendering surfaces separate under one typed layout authority. |

The ROZT workspace is normally a tiled, non-overlapping rectangle. In a 2D-only layout its backing
area is approximately the sum of the old pane backing areas. In a mixed layout the shared canvas
also has a transparent region behind the 3D pane; for a 2x2 layout with one equally sized 3D pane,
that is about one third more 2D backing area than three pane canvases. This is a real cost, not
assumed away. It is accepted because the framebuffer is cheap relative to duplicated scientific
textures and because it preserves one residency authority; telemetry must still verify that claim on
the benchmark matrix.

Viewports and scissor tests provide exact clipping. One context provides one scheduler, one set of
programs and buffers, one texture residency authority, one upload queue, and no duplicate upload
when the same resource is visible in more than one 2D pane. It also eliminates cross-context
admission and context-count failure modes.

The tradeoff is that context loss affects every 2D pane in that workspace. That is acceptable and
simpler to recover correctly: immutable decoded CPU resources remain authoritative and rebuild one
GPU cache once. Hidden workspaces release their compositor GPU residency but retain bounded shared
CPU cache authority. Startup validates the framebuffer extent against `MAX_VIEWPORT_DIMS` and
reports a typed unsupported-layout error rather than silently creating per-pane fallback contexts.

Revisit the decision only with measurements showing that the shared backing surface or atomic
layout work is the limiting cost on supported hardware. The comparison must keep the same retained
scene, upload budget, DPR, visible panes, overlays, and cache state; otherwise it is not an
architecture comparison. A permanent second production renderer is not the benchmark mechanism.

### One workspace layout and mixed 2D/3D surfaces

Treat the workspace as one typed layout even though it uses several pane surfaces.
`WorkspaceSurfaceLayout` owns pane IDs, rectangles, clipping, z-order, visibility, and input
routing. Backends consume the same atomic layout revision:

```rust
enum PaneSurfaceBackend {
    SharedWebGl2dViewport,
    ServerVolumeFrame,
    BrowserWebGpuVolume,
}
```

The workspace WebGL2 surface renders each 2D pane's intensity planes, label passes, object buffers,
tracks, and other retained overlays under that pane's camera and scissor. DOM elements provide pane
chrome, measurement anchors, and pointer targets without owning bulk scientific pixels.

A browser-rendered 3D pane cannot safely share that canvas: WebGL2 and WebGPU contexts cannot draw
through one canvas, and copying a WebGPU result through CPU/ImageBitmap into WebGL would add the
very synchronization and bandwidth this redesign removes. Its WebGPU canvas is therefore
positioned in its assigned pane rectangle and participates in the same layout/lifecycle state.
Switching between a 2D and 3D pane is an atomic backend/layout transition, not independent CSS
guesswork.

Server-rendered 3D frames may remain on their persistent presentation canvas initially. They can
later become a WebGL image pass only if measured upload/compositing results show a benefit and the
uploads cannot interfere with 2D texture admission. A future all-WebGPU compositor could truly use
one device for 2D and browser 3D, but WebGPU availability and the required WebGL2 baseline make
that a separate evidence-driven migration rather than a prerequisite.

Thus the unification boundary is one layout authority, one WebGL2 canvas for compatible 2D panes,
one renderer service, one scheduler, and shared typed CPU resources. Server-frame and browser
WebGPU 3D remain separate surfaces governed by that layout; there is no copying bridge between GPU
APIs.

### Semantic front/back state

Separate presentation from acquisition:

- `front`: last admitted semantic scene and its coverage;
- `desired`: current cut/time/source/level plus camera;
- `building`: desired-scene coverage and pending resources;
- `available`: immutable CPU/GPU resources, independent of pane generation.

Pan/zoom reprojects `front` immediately. Same-plane tiles can extend coverage progressively.
Cut/time/source changes build separately and swap only at the chosen coverage threshold. Pyramid
replacement is ordered coarse-to-fine, with the currently useful level retained underneath until
replacement coverage exists. Network latency affects refinement, never input feedback.

## CPU cache and transport representations

The server currently sends useful fixed plane fragments, which avoid transferring a complete 3D
storage chunk for a thin plane. That is not inherently wrong. The error is pretending this is one
universal client chunk representation.

Use a typed representation hierarchy:

- `StoredBlockId`: immutable source/storage chunk identity;
- `PlaneFragmentId`: block plus plane, cut, and fixed crop;
- `DecodedResource`: either a full typed block or a plane fragment;
- `GpuTileId`: decoded resource plus GPU representation version, excluding LUT/camera state.

If a full decoded block is already resident, derive intersecting XY/XZ/YZ fragments locally. If it
is absent and a thin remote plane fragment is materially cheaper, fetch that fragment. Browser 3D
may request full blocks and thereby warm later planes. This hybrid policy preserves bandwidth
without claiming that all planes share bytes they do not possess.

Revisit `RZC1` before adding workers. Its decoder currently copies response bytes into Rust vectors
and presentation then creates another JavaScript typed array before upload. A versioned successor
can use an aligned index table plus contiguous scalar payload so validated typed views can refer to
the response buffer without per-element endian conversion on little-endian browsers. Keep strict
length, type, alignment, and revision validation in shared Rust code.

## Multithreading decision

Do not make shared-memory Rust/WASM threads a prerequisite. They require cross-origin isolation,
atomics-enabled builds, compatible dependencies, and more difficult deployment/debugging. They do
not solve a renderer that uploads or rebuilds on camera movement.

After the retained path and zero-copy investigation, introduce independent Rust/WASM workers only
for measured main-thread work such as label decompression, large scalar conversion, derived-plane
extraction, or geometry generation. Worker communication uses a shared Rust protocol crate:

```rust
enum DecodeCommand { Decode(DecodeRequest), Cancel(RequestId) }
enum DecodeResult { Ready(DecodedDescriptor), Failed(TypedFailure) }
```

Payload buffers are transferred as `ArrayBuffer`s rather than serialized into JSON. A tiny fixed
JavaScript bootstrap may create workers and forward buffers, but it does not interpret tile keys or
renderer state. Results carry request, dataset publication, source revision, scalar type,
dimensions, byte length, and checksum/validation fields so stale or malformed work is rejected.

Worker admission remains bounded. More parallel decoders must not cause a larger upload burst.
Evaluate `OffscreenCanvas` only after retained main-thread WebGL is measured; moving the context to
a worker complicates pane composition, overlays, context recovery, and browser compatibility.

Worker implementation is justified when real traces show either:

- decode/preparation tasks repeatedly exceed 4 ms on the UI thread; or
- long tasks/input latency remain after camera and upload paths satisfy their invariants.

## Overlay integration

Immediately skip allocation/clearing for empty overlays. Then migrate high-volume objects, tracks,
labels, selections, and annotation geometry into retained GPU buffers governed by the same pane
camera. Selection changes update flags/buffers, not one primitive or draw call per object. Small
interactive editing handles may remain DOM/Canvas temporarily if they share the exact camera
transform and are proven cheap.

## Migration stages

### Stage 0 — restore a trustworthy baseline

- Remove the camera-dependent canvas resizing workaround.
- Use one fixed backing-size policy per layout/DPR revision.
- Keep the empty-overlay fast path.
- Add telemetry and collect warm/cold traces in a real hardware-accelerated browser.
- Record current correctness and speed on the benchmark matrix below.

### Stage 1 — retained renderer core

- Add typed renderer commands, resource identities, state reducer, and one frame scheduler.
- Move WebGL program, buffer, texture, and camera ownership into Rust.
- Retain current CPU fragment transport initially.
- Prove warm camera/LUT frames have zero fetches, uploads, allocations, and tile-plan rebuilds.

### Stage 2 — explicit residency and bounded uploads

- Separate upload admission from drawing.
- Allocate stable texture storage and update subregions.
- Add GPU budgets, pinning, eviction telemetry, upload limits, and context-loss reconstruction from
  the authoritative CPU cache.
- Test direct uploads versus pixel-unpack buffering/fences on real hardware; keep only the measured
  winner.

### Stage 3 — semantic front/back and level transitions

- Implement coverage-owned front/building scenes.
- Add level hysteresis, coarse/fine ordering, and deterministic swap thresholds.
- Remove timing-based image replacement and the current controller's coupled cache/presentation
  reconciliation.

### Stage 4 — coordinated pane surfaces and retained overlays

- Introduce the atomic `WorkspaceSurfaceLayout` used by WebGL2, server-frame, and WebGPU pane
  backends so mixed 2D/3D layouts cannot drift or overlap incorrectly.
- Replace independent pane contexts with one workspace WebGL2 compositor. Publish each 2D pane as a
  typed viewport/scissor rectangle and keep one texture residency and upload authority.
- Move labels and high-volume object/track geometry into retained GPU passes.
- Preserve independent pane cameras, semantic revisions, and clipping.
- Keep browser WebGPU 3D on a separate surface driven by the same atomic layout revision; do not
  introduce a GPU-to-CPU copying bridge between WebGPU and WebGL2.

### Stage 5 — transport copies and workers

- Introduce the aligned zero-copy-capable binary response if measurements justify it.
- Add typed Rust/WASM decode workers only for remaining measured long tasks.
- Keep worker concurrency and upload queues bounded.
- Consider OffscreenCanvas only as a separately measured follow-up.

### Stage 6 — remove superseded paths

- Delete immediate-mode per-frame tile-object construction and the old JavaScript texture map.
- Remove duplicate per-pane scheduling and renderer-specific cache truth.
- Update the earlier client-rendering plan's implementation status to match reality.
- Retain one production renderer, with diagnostic switches rather than permanent fallback paths.

## Benchmark matrix and gates

Test with hardware acceleration explicitly confirmed, at DPR 1 and 2, using both one-pane and
XY/XZ/YZ layouts:

- large 2D multichannel image;
- 3D multichannel image with anisotropic spacing;
- high zoom crossing fixed transport crops;
- pyramid-boundary zoom;
- cached and uncached cut/time changes;
- visible labels with many identities;
- visible measurement objects/tracks;
- analysis pane and multiple image tabs;
- a remote/throttled connection after a warm cache;
- context loss and tab hide/show.

Required gates:

1. Warm pan/zoom presents at display cadence on the reference workstation and performs exactly zero
   source requests and texture uploads.
2. Warm camera CPU work is below 2 ms at p95; input-to-present is below two display intervals at
   p95.
3. A missing tile, slow connection, or failed refinement never blanks, moves, or semantically
   corrupts the front scene.
4. Each immutable GPU tile uploads at most once per context residency; eviction/reupload is counted
   and explainable by the byte budget.
5. No interaction resizes the canvas or recreates the WebGL context.
6. Display-only changes fetch zero scientific bytes.
7. New-cut/time/level swaps are deterministic and never mix incompatible source values.
8. Empty overlays allocate/clear no pane-sized backing store.
9. Worker-disabled and worker-enabled results are pixel-identical for deterministic fixtures.
10. Memory remains within explicit CPU/GPU budgets under multi-tab stress.

## Decisions deliberately deferred until evidence

- pixel-unpack buffers versus direct `texSubImage2D`;
- atlas/page textures versus one texture per immutable fragment;
- exact upload byte/time budget;
- whether zero-copy response views remove enough decode work to avoid workers;
- worker count and whether a dedicated rendering worker is worthwhile;
- final GPU sharing scope across analysis and main workspaces.

These are implementation choices, not architectural loopholes: none may violate the warm-camera or
semantic-correctness invariants.

