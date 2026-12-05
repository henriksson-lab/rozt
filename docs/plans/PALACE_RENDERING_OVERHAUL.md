# Palace-native rendering overhaul

## Objective

ROZT's native server renderer must use Palace as a long-lived interactive runtime, not as a
one-frame image conversion helper. One Palace `RunTime` owns each Vulkan worker for its lifetime;
dataset operator graphs, GPU allocations, pipelines, request/use tables, residency, and
progressive raycasting state survive camera requests. The portable WGPU scene renderer remains
the browser backend and the native fallback for scenes Palace cannot yet represent exactly.

## Architecture

```text
HTTP/WebSocket camera request
        |
        v
ROZT per-session newest-frame admission queue
        |
        +-- capability: native scalar scene -------------------------+
        |                                                            |
        |       PalaceNativeService (sendable request handle)        |
        |                       |                                    |
        |       dedicated `rozt-palace-vulkan` OS thread             |
        |                       |                                    |
        |       PersistentFrameRenderer (thread-affine)              |
        |          - one Palace RunTime                              |
        |          - cached LOD operator graph per source            |
        |          - Palace CPU/GPU storage and state caches         |
        |          - Vulkan feedback-table progressive raycaster     |
        |                       |                                    |
        |       paired RGBA + physical first-opacity depth ----------+
        |
        +-- otherwise: ordered portable scene -> WGPU/native fallback
        |
        v
demand-driven attachments -> depth-aware overlay fallback -> PNG (+ PFM only when requested)
```

Palace objects never cross threads: `RunTime`, Vulkan state, and operator graphs are deliberately
not `Send`. Only paths, camera values, scalar transfer parameters, and completed owned attachments
cross the worker boundary.

## Backend selection contract

Backend choice is capability-based, not exception-driven. Native Palace is currently eligible
only when all of the following are true:

- one through four enabled scalar channels from co-registered visible images;
- each channel is one three-dimensional selection; C/T axes are supported when a displayed
  channel and one timepoint select a raw Z,Y,X subvolume;
- a lone channel may use volume or isosurface mode; multi-channel scenes currently use volume mode;
- multi-source inputs have compatible pyramid geometry; each source may have an independent
  proper-rigid placement, sampled by transforming the shared physical ray into source space
  without resampling or image-space blending;
- selected/all categorical label previews may be filled or surface-only, flat or shaded; their
  bounded dense preview is composited on the GPU against the scalar raycaster's physical depth;
- a lone visible image or each member of a compatible multi-image scene may be rigidly placed.
  Their physical union defines entry/exit generation, while each source keeps its own cached
  pyramid and source-local sampling transform.

The scalar LUT preserves ROZT's window, color, opacity, inversion, and depth-range multiplier.
Annotations, categorical label masks, and object point spheres are composited in Palace before
readback. Trails and mixed point/mask scenes retain the shared depth-aware CPU fallback. Ordered
scenes with more than four channels or incompatible pyramid geometries stay on the portable scene
renderer until Palace has an equivalent generalized scene operator. C/T
selection is a Palace slice operator over the source pyramid, not a materialized temporary volume,
so it retains native chunk loading, LOD, residency and cache identity.

This boundary must expand by adding equivalent Palace functionality. It must not silently flatten
a richer scene into a single volume.

## NGFF source contract

Palace discovers both the NGFF 0.3/0.4 top-level `multiscales` layout and the NGFF 0.5
`ome.multiscales` layout. Explicit NGFF dataset paths are opened before recursive hierarchy
discovery, because valid stores may contain auxiliary non-Zarr directories. Palace retains the
declared per-level scale. Translation and multi-image placement remain ROZT scene concerns.

## Progressive rendering

Palace's first requests populate feedback tables and resident chunks; subsequent requests refine
and then reuse the final state. ROZT transports an explicit `preview`/`final` state instead of
inferring refinement from image differences. A camera generation may publish a preview, but an
older generation may never overwrite a newer camera frame.

Current protocol:

1. The shared `VolumeRenderIntent` wire type distinguishes `interactive`, `settled`, and `final`.
   This is one Rust type used by browser and server, so casing and variants cannot drift between
   hand-written contracts. `final` means that an interactive image for the same scene key is
   already visible.
2. Interactive work gets a 5 ms Palace deadline and publishes one useful preview. Settled work
   gets bounded 50 ms passes. Intermediate settled passes resolve only a GPU version: they do not
   read RGBA/depth, composite overlays, encode PNG, or cross the socket.
3. The server owns convergence. It pushes at most a first useful preview and the final image. A
   `final` request skips even that settled preview, retaining the matching interactive image until
   the full-resolution final image is ready.
4. The socket receives new camera messages concurrently with convergence. A new generation
   replaces that session's queued request immediately; only the already-submitted bounded Vulkan
   pass is non-preemptible. If that pass is interactive, its completed image is still useful and
   is published monotonically while the newest pending pose follows it. This prevents fast pointer
   input from starving presentation merely because no request survives unchanged for one complete
   render. Refinement never gets this exception and returns to the tail of the global fair queue.
5. Browser presentation retains the previous correct frame until another valid frame arrives. It
   accepts monotonically newer interactive request ids from the current immutable scene, rejects
   out-of-order decode completion and every old scene/tab revision, and reserves busy/refinement
   state changes for the actual latest request.

Color and depth are separate demands. Plain volume display reads colour only. Physical ray depth
is read only for an explicit PFM request or for an overlay that needs the CPU fallback. Projected
point, segment and triangle annotations share one typed primitive representation and are now a
Palace Vulkan operator before rechunking: each output tile consumes the corresponding padded,
GPU-resident raycaster `state_depth` cache and produces composited RGBA, so only completed colour
is read back. Detection points use a separate coverage-scaled sphere raster/resolve pass against
that same physical depth; trails and mixed mask/point ordering retain the exact CPU fallback.

## Resource policy

- One runtime on the explicitly selected Vulkan device, initially one server worker. The Teresa
  profile selects device 0 instead of initializing every compatible device and duplicating GPU
  allocators that a single interactive frame cannot use.
- CPU and GPU Palace budgets are explicit server configuration (`--palace-cpu-cache-bytes` and
  `--palace-gpu-cache-bytes`), not hidden per-frame constants.
- Cached source graphs have bounded LRU eviction (`--palace-cached-datasets`). Revision-aware
  invalidation remains required for datasets replaced in place.
- Multiple users share immutable source/GPU residency; camera and progressive output state remain
  request/session scoped where Palace operator identity requires it.
- One owned portable-renderer context is shared by all dataset/tab sessions. It pre-acquires WGPU
  and compiles the fixed scene/annotation pipelines during server startup, but is not a leaked
  static: normal application teardown still drops the driver cleanly.
- PNG encoding and network transport remain outside Palace and are timed separately. Socket
  telemetry reports session preparation, scene/overlay preparation, queue wait, visible
  GPU/readback, overlay, encode, packaging, codec/wire bytes, and hidden refinement
  pass/GPU/queue totals. Binary volume protocol version 4 carries the added scene-preparation
  phase explicitly rather than folding it into unattributed wall time.

## Measurements

Release build, 560x406, `ahlgren-stitched-ahlgren_5a_tissue_v4_combined_down`, 2026-10-24:

| Route/state | Time |
|---|---:|
| portable-demand warm, current build | about 170 ms |
| persistent Palace, first cold preview | 1234 ms server / 1268 ms loopback |
| persistent Palace, final warm frame | 23.8 ms server / 27.2 ms loopback |
| persistent Palace, new-camera preview, median | 50.1 ms server / 53.3 ms loopback |

Explicit phase instrumentation first showed 107-118 ms server time, dominated by 94 ms rebuilding
camera-independent annotation geometry. Annotation bindings are now cached by the exact image
recipe/transforms, annotation roots and revisions, and movie visibility state; successful edits
invalidate the bounded cache. On the final deployed build, seven settled frames report 23.8 ms
median server time and 27.2 ms loopback end to end. Median phases are: preparation 5.2 ms, Palace
GPU resolve/readback 6.4 ms, annotation overlay 6.5 ms and PNG encode 3.9 ms. The remaining warm
cost is no longer disk access or GPU residency.

The headless adapter uses a 5 ms interaction budget and 50 ms idle budget. Deadlines are
scheduling hints rather than hard Vulkan preemption boundaries. The old browser-polled design paid
full RGBA/depth readback, overlay, PNG and transfer on every progressive pass. The current server
loop keeps those passes GPU-only and transports at most two images, or just the final image after a
matching interactive preview. Image resolution, sampling and transfer quality are unchanged.

At 1000x700 on `ahlgren-stitched-ahlgren_5a_tissue_v5_hard_down`, the pre-change settled loop took
about 13 visible passes at roughly 92 ms/pass (median GPU 60 ms, overlay 13 ms, PNG 8 ms). The first
server-owned-convergence build reduced that to two transported images; a warm interaction measured
51 ms wall for the 500x350 interactive preview, then 676 ms to the 1000x700 final while five hidden
passes consumed 319 ms. The `final` intent removes the redundant full-size settled preview after
interaction. Re-run the benchmark after each renderer or driver change; cold source residency and
warm camera interaction are intentionally reported separately.

Final release verification on the same dataset and 1000x700 target produced one 500x350
interactive preview and one final image—no full-size preview or intermediate images. The first
run was 133 ms wall for the preview and 565 ms from final request to final image (six hidden passes,
447 ms refinement); the next camera was 184 ms and 513 ms respectively (six hidden passes,
442 ms refinement). After moving projected annotations onto Palace Vulkan, a warm interaction
preview was 27 ms wall/25 ms server and final visible work was 21 ms: 3.8 ms Palace
resolve/readback, zero separate overlay time, 8.8 ms PNG, and 2.2 ms Base64 packaging. (Idle
convergence varies with the camera's missing residency: 6-12 hidden passes in these samples.) Queue
wait stayed below 0.6 ms even across all hidden passes. Sending an obsolete full-size final camera
immediately followed by a newer interaction camera returned only the newer request id; its preview
rendered in 35 ms.

`scripts/benchmark_frame_server.py` measures single HTTP passes and parses every `Server-Timing`
phase. `scripts/benchmark_frame_socket.py` exercises the browser's actual interaction sequence
(half-sized `interactive`, then full-sized `final`) and reports the socket telemetry without
requiring a Python WebSocket package.

After a process restart, the first useful preview is 1234 ms server time (down from the previous
1398 ms measurement); it then refines progressively. In the recorded cold run, seven initial
requests plus seven settle requests reached `final`. A new camera after source residency converged
in three requests. Startup prewarming keeps the first overlay pass near 38 ms rather than the
previous roughly 215 ms and prevents a newly opened browser tab from recompiling WGPU pipelines.
The benchmark can now distinguish fixed warmups from explicit `--settle-final`, omit bulky sample
rows with `--summary-only`, step orbit values, and send the same scoped-view header as the browser.

Browser tabs scope mutable display recipes with `X-ROZT-View`, but immutable dataset revisions are
now cached globally by dataset identity. Previously scoped requests looked up a scoped key and
inserted an unscoped key, re-hashing Zarr metadata on every ordinary UI frame. Hashing also runs
outside the revision-map lock so opening one dataset does not serialize unrelated opens.

The synthetic CZYX two-channel fixture was first exercised with one channel enabled: the first
native pass was an explicit preview, the next final, and final warm frames were about 6 ms server
time at 192x144. Two co-registered enabled volume channels now remain native as well: both scalar
fields are sampled at the same physical ray step and Beer-Lambert-corrected/composited inside one
Palace Vulkan dispatch. This is not post-render image blending. Offline SPIR-V compilation and an
actual Vulkan server-route test cover the new variant; richer scenes remain on the exact portable
route.

The persistent route is faster for steady-state and interactive navigation. Cold refinement is
still dominated by Palace residency and is deliberately exposed as progressive previews rather
than hidden by quality-reducing resolution changes.

Single-volume review checkpoint, 2026-10-25, release server on
`ahlgren-stitched-ahlgren_5a_flat_down_center`: a burst of ten camera positions at a 1000x700
target returned only generation ten. Its 500x350 interaction frame was visible after 64 ms and
the following lossless 1000x700 final frame after 23 ms on the warm source. The visible preview
spent 11.7 ms in Palace resolve/readback and 3.6 ms in lossless WebP. Lossy WebP reduced bytes but
took 19.6 ms to encode the same-sized preview on this host, so it remains an explicit motion-only
option and is off by default. At 900x560, full-size new-camera volume previews measured 42.8 ms
median server time (28.6 ms Palace resolve/readback, 9.3 ms lossless encoding).

After the contiguous one-/two-channel Vulkan descriptor split, a warm browser-protocol burst of
ten cameras at a 1000x700 target again returned only generation ten. The 500x350 visible preview
used 23.2 ms server time (13.7 ms Palace resolve/readback and 4.2 ms lossless WebP); the following
1000x700 settled frame was visible in 29.5 ms, with only 0.6 ms resolve and 20.0 ms encoding. A
cold/nonresident preview remains much slower (142 ms resolve in the recorded run), which keeps
source residency—not transport—the next single-volume bottleneck. The benchmark also caught and
fixed a one-channel descriptor-layout panic before deployment.

The cold-path follow-up removed pyramid depth from the Vulkan pipeline identity and prewarms the
one-channel volume, isosurface, and two-channel volume variants on a tiny procedural source at
worker startup. More importantly, interactive feedback now prioritizes the coarsest requested LOD
across every channel before finer bricks. A one-brick seed remains bounded; an eight-brick trial
made the preview complete but slower (432 ms wall), while the previous fine-first one-brick path
took 279 ms and returned an almost empty 348-byte image. On the deployed coarsest-first build, the
first request after a full restart returned a complete 500x350 preview in 33.5 ms wall / 27.1 ms
server (17.4 ms resolve, 4.3 ms encode), followed by the lossless 1000x700 final in 86.8 ms wall
including two hidden refinement passes. The LOD priority has a two-channel ordering test so the
second channel tensor offset cannot be mistaken for a coarser pyramid level.

Cold timings are storage- and source-shape-dependent rather than a fixed 33.5 ms. A later clean
process run on `ahlgren-stitched-ahlgren_5a_flat_down_center` measured a 250x175 first preview at
313 ms end to end, of which 255 ms was Palace resolve/source conversion and only 0.6 ms encoding.
After convergence, five distinct camera poses on one socket measured 14.3-15.7 ms end to end at
the same interaction size (7.9-8.2 ms resolve and about 1.1 ms encoding); the following lossless
1000x700 final took 78.4 ms including two hidden refinement passes. Repeating an already-resolved
pose took 6-8 ms. A trial that eagerly warmed every integer dtype with a synthetic production-size
brick stalled startup and was rejected: JIT conversion identity includes exact brick element
count, so enumerating dtypes does not solve arbitrary NGFF chunk shapes. The next cold-path change
must eliminate or asynchronously specialize that conversion, not transfer the delay to startup.

That conversion has now been removed for the single selected-volume path. Palace's raycaster was
already generic over `uint8`, `uint16`, `uint32`, and `float32`; ROZT now retains the source graph
in its native scalar type and samples those bricks directly instead of materializing a second f32
pyramid. Tiny 8^3 inputs precompile the four raycaster dtype variants because their pipeline
identity is independent of data/chunk dimensions. On the same clean-process uint16 benchmark,
the first visible 250x175 preview fell from 313 to 176 ms and convergence plus the lossless
1000x700 final fell from 415 to 188 ms. Five subsequent distinct poses remained 14.6-29.2 ms end
to end (four were 14.6-17.0 ms). The encoded outputs had the same byte counts as the converted
baseline, and the focused real-Vulkan server route test remained green. Mixed-type multi-source
rendering intentionally retains the conversion path until its ordered-scene work is expanded.

The deployed native-scalar checkpoint preserves that one-volume path. On a freshly restarted
release server, the first 250x175 preview for
`ahlgren-stitched-ahlgren_5a_flat_down_center` took 173 ms wall time (151 ms Palace resolve) and
the following lossless 1000x700 settled frame took 178 ms including four hidden refinement passes.
Once warm, five distinct 250x175 camera poses took 22.0, 15.2, 15.6, 14.6, and 30.9 ms wall time;
the following lossless 1000x700 settled frame took 85.7 ms including two hidden passes.

The 2026-10-25 public checkpoint after worker-boundary telemetry and removal of the accidental
three-/four-channel eager prewarm was measured through the browser's binary WebSocket protocol.
A burst of five cameras after a clean process published only generation five: the cold 500x350
preview took 210.8 ms wall / 162.0 ms server, including 153.8 ms inside the Palace worker. Its
1000x700 final arrived 185.4 ms after the final request, with 142.8 ms spent in four hidden
refinement passes and 38.4 ms in the only visible final pass. A new warm camera burst took 69.7 ms
wall / 28.2 ms server for the 500x350 preview (19.1 ms Palace worker, 5.5 ms WebP) and 96.4 ms to
the 1000x700 final, including two hidden passes. This is the evaluation point before broadening
the Palace-native scene compositor: it separates remaining source-residency/refinement cost from
the already-small queue and transport overhead.

The same native-dtype path now handles one through four co-registered volume channels in one
ordered ray march. The initial two-channel failure was a test-oracle error: at full default opacity
the first channel correctly occluded the second after convergence. The replacement low-opacity
Vulkan gate converges a four-channel red/green/blue/yellow scene and disables each channel in turn,
requiring all four final images to change. Offline gates compile the two-, three-, and four-channel
shader variants. On the deployed `newvol-test-two-channel-gradient` path, the cold 250x175 preview
took 164 ms wall time, then distinct warm poses took 26 and 13 ms; the following lossless 1000x700
settled frame took 73 ms including two hidden passes. The worker boundary itself is now reported as
`gpuMs`/`gpu_worker`, so shader initialization and Palace queue/resolve time cannot disappear into
an unattributed gap in pointer-to-frame telemetry. Eagerly prewarming every dtype times every
3/4-channel variant added roughly 1.9 seconds to the first request and was removed; those less
common variants compile lazily while one- and two-channel variants remain warm. Different scalar
dtypes still share the correct f32 conversion fallback; same-dtype u8/u16/u32/f32 sources remain
native.

The first native scene expansion is isosurface mode in the same persistent Palace raycaster. It
keeps the previous scalar in a per-pixel GPU progress buffer so crossings remain correct across
deadline/residency resumes, shades a two-sided source gradient, and uses the same hidden-refinement
graph. On the same dataset at 900x560, new-camera isosurface previews measured 38.8 ms median
server time (21.0 ms Palace resolve/readback, 7.9 ms encoding). A warm final 450x280 isosurface
measured 11.0 ms end to end. The variant has an offline GLSL-to-SPIR-V test in addition to the
route capability test.

The next contained expansion admits a single rigidly placed image, including the case where the
tab's primary image is hidden and a secondary dataset is the only visible source. NGFF source
translation, proper rigid placement, and the reference image's translation are reduced to one
source-local-to-reference-local rigid matrix. Palace transforms the volume box for entry/exit
generation while sampling the original cached pyramid; depth remains physical because rigid
placement preserves distance. A Vulkan test requires an actual translated procedural volume to
move on screen, while CPU tests pin XYZ-to-Palace-ZYX conversion and secondary-source selection.

The rapid-input checkpoint addresses a threshold effect observed in the UI: slow rotation was
smooth, while faster motion stopped producing useful frames. The renderer was not suddenly more
expensive; every completed active frame was discarded whenever a newer pointer event existed, so
a 60 Hz input stream could starve a 30–50 Hz renderer indefinitely. The socket now publishes the
already-running interactive result and keeps only the newest pending pose. Admission also compares
the request generation assigned before concurrent scene preparation; task arrival order cannot
let an older prepared request supersede a newer camera.

On the deployed release, a cold burst of twenty 500x350 cameras published the active request at
225 ms and the newest request at 253 ms, rather than waiting for input to stop. Repeating warm
published an intermediate camera at 65.0 ms and the newest at 79.6 ms—14.5 ms later. Their server
work was 23.0 and 19.6 ms respectively, including 14.6/11.0 ms in the Palace worker, 3.4/3.7 ms
scene preparation, and 5.0/4.8 ms lossless WebP encoding. The newest camera's 17.8 ms queue time
was the bounded active pass ahead of it, not accumulated pointer events. The subsequent lossless
1000x700 final arrived at 99.5 ms including two hidden refinement passes. Protocol v2 exposes the
scene-preparation phase directly, and the public server is running this checkpoint.

The follow-up explains the remaining slow/fast threshold more precisely. Angular displacement was
not the cause: twenty-camera bursts with 1, 3, 8, and 16 degree steps all kept warm 500x350
interactive work around 19--23 ms. Instead, the client had learned a preview scale against a
30 ms target while slow pointer events arrived below that rate; fast input then arrived at the
browser's 60 Hz paint rate and crossed the renderer's service boundary. Worse, replies from
superseded request IDs were excluded from scale adaptation, hiding the overload evidence. The
client now targets 14 ms, includes every monotonic interactive preview as an adaptation sample,
and uses its queue time even when a newer camera is pending. Palace's moving-camera slice is 5 ms;
its current dispatch granularity still makes a typical quarter-scale resolve about 10 ms, so the
client scale is the effective control. A warm sixty-camera 250x175 burst retired the active frame
in 17.1 ms and the newest pose in 31.1 ms (14.0 ms server work, 10.0 ms resolve/readback, 0.7 ms
lossless WebP); the bounded queue contained one 11.6 ms predecessor rather than accumulating all
sixty requests. The following 1000x700 lossless final remained full quality.

Palace readback now also writes directly into the owned RGBA transport allocation and reuses up to
four completed, exact-layout host-visible staging buffers. This removes the generic intermediate
CPU chunk and its second full-frame copy while keeping upload-buffer reuse epoch-safe. It passed
the real-Vulkan annotation/mask/object route gate. The warm interactive timing remains dominated
by the GPU deadline/fence rather than allocation, so this is a memory-path cleanup rather than the
source of the frame-rate gain.

Independent proper-rigid image placements are now handled by the same native ordered ray march
when the sources have compatible pyramid geometry. The renderer constructs the physical union box,
generates entry/exit rays in that reference space, and carries one inverse source transform per
volume into the shader; samples outside an individual source are transparent rather than causing
the other sources to disappear. Co-registered sources retain a compile-time legacy shader variant,
so the generalized matrix path costs nothing on the common single-volume case. The focused Vulkan
route gate now rotates and translates the second source and requires both native admission and a
changed output. Offline gates compile placed and unplaced variants for two through four channels.
In its 64x48 procedural two-source fixture, the placed variant cost 489 ms for cold pipeline
creation and 12.4 ms warm, versus 20.0 ms for the co-registered frame measured earlier in the same
run; a repeated placed frame was pixel-identical. The cold compile is explicit telemetry, not a
steady-state transform penalty.

The user's remaining slow/fast rotation cliff exposed a client presentation error rather than a
new GPU cost. Once one render was overtaken, the completed older preview was deliberately shown as
useful monotonic feedback, but it marked the current camera key as previewed; the actual newest
interactive reply was then suppressed. Interactive previews now always replace the canvas in
increasing request-id order. Only repeated settled-refinement checkpoints are hidden, and a final
frame always replaces its preview. The invariant has a focused UI regression test. On the deployed
specialized release, a warm sixty-camera 250x175 burst published an active frame and the newest
pose within 74 ms total; the newest pass used 16.6 ms server time, including 9.6 ms resolve/readback
and 1.0 ms lossless WebP. The queue held one 14.7 ms predecessor, not sixty camera requests. The
700x500 single-volume lossless result is byte-identical to the pre-generalization baseline (SHA-256
`a33fc03142d8114ddaa39b849122cd9072a65d880472a72095c36ca645a256b3`, pixel AE 0).

### Persistent physical graph overlays (2026-10-26)

Large vessel/trace graphs exposed a separate rotation cost: each camera frame expanded typed
annotations, scanned annotation metadata once per projected primitive, rebuilt screen-space
records on the CPU, and cloned large identity maps into the isolated render session. This was
close to quadratic for some graphs and made the overlay cost scale with selection/graph size even
though its physical geometry had not changed.

The graph lane is now revision-owned and camera-independent. `LocalSession` keeps shared expanded
annotation geometry, shared source/owner/display maps, and one immutable thirteen-word physical
point/segment packet. Palace uploads that packet under a stable process-local cache identity. On
rotation, a Vulkan compute pass projects and rasterizes one physical primitive per invocation,
then a resolve pass compares its physical ray distance with the same raycaster first-opacity
depth used by the volume. `show_through_volume` is represented explicitly rather than emulated by
a later 2-D blend. Non-graph annotation shapes retain the exact projected fallback. A prepared
binding cache shares the complete annotation revision into each frame session, while annotation
mutations invalidate the binding and rebuild a new packet.

Protocol v4 reports annotation projection separately from session, scene preparation, Palace
graph construction, GPU resolve/readback, overlay, and encoding time. On
`ahlgren-human-omezarr-BLAZE_pancreas_disc_align-d2ab78f1`, after cold annotation discovery, warm
140x102 moving frames measure 20--30 ms server work: about 6 ms scene preparation, 2--4 ms
annotation handoff/fallback projection, and 9--19 ms Palace work. Before immutable metadata
sharing, scene preparation alone was 18--23 ms; before the persistent GPU graph path, warm frames
were about 250 ms. A full 560x406 settled frame first presents in about 20--30 ms and then refines
to full quality without changing the moving-frame policy. The plain-volume control
`ahlgren-stitched-ahlgren_5a_flat_down_center` measures 13--16 ms for warm 140x102 motion and 44 ms
end-to-end for a full 560x406 frame including two refinement passes.

A thirty-camera warm burst on the graph-heavy dataset published an active camera at 66.8 ms and
the newest pose at 92.7 ms. Only those two useful frames rendered: the newest pass waited 23.9 ms
for the bounded active predecessor rather than accumulating twenty-eight stale cameras, and then
used 26.3 ms server time. This is the intended behavior when input arrives faster than rendering.

The first deployment still had a graph-specific cold-path defect on that dataset. Binding eight
alternative graph layers called `LocalSession::layer_channels()` once per expanded primitive;
that helper includes storage diagnostics, so 19,082 display primitives repeated the same source
inspection 19,082 times. A clean 200x140 first preview spent 44.82 s in scene preparation and
45.05 s end to end. Image calibration and fallback color are now computed once per image, source
style IDs use an indexed set, parsed layer revisions are shared with copy-on-write semantics, and
independent GeoJSON files parse in parallel. The same cold preview now spends 2.43 s preparing the
complete eight-layer scene and 2.67 s end to end; per-layer display copying fell from 3.3--8.0 s
to 1.6--6.9 ms. Subsequent 200x140 rotations take 27--46 ms with effectively zero queue time.

Full 1000x700 convergence on this graph-heavy scene can still take roughly 0.4--0.7 s. The client
therefore learns settled-frame cost per scene and lengthens its quiet-period debounce (bounded to
110--450 ms), preventing natural pauses during a drag from repeatedly launching expensive work
that the next pointer event supersedes. A new scene starts moving at the 0.20 resolution bucket
and only increases it from measured end-to-end performance.

The browser keeps a measured per-scene interaction profile. It includes server queue/render,
transport, decode, and presentation time, chooses among bounded 0.20--0.75 resolution buckets to
target 75 ms (10--15 fps), and always requests a full-resolution settled frame 110 ms after input
stops. This is resolution adaptation backed by observed service time, not a fixed dataset hack.

### Revision scenes and hybrid GPU graph raster (2026-10-27)

The complete graph-heavy rendering path now has six explicit invariants:

1. Every socket `SetVolumeScene` revision owns a shared `OnceLock` containing its prepared
   `LocalSession` and object markers. Camera requests clone that immutable prepared state instead
   of applying movies, resolving annotation revisions, and rebuilding overlay bindings again.
2. Physical graph records are projected and clipped entirely in Vulkan. Short screen-space
   primitives rasterize directly from their projection invocation; long primitives enter a
   16x16 screen-tile index, so their cost follows covered tiles rather than the whole pane.
3. The thirteen-word graph record tensor has a revision-stable Palace identity. Its GPU buffer is
   therefore reused across rotations; camera basis and frame extent are the only changing input.
4. Projection produces compact screen records on the GPU. There is no CPU round trip or
   camera-dependent graph allocation. Non-graph shapes deliberately remain in the exact fallback.
5. Hidden Palace refinement passes update volume residency without rerunning graph projection,
   raster, resolve, readback, or transport. The graph is composed only for a visible checkpoint.
6. Protocol v4 carries CPU overlay preparation plus GPU project/bin, tiled raster, and resolve
   timings as separate fields. Vulkan timestamps are read on the following graph dispatch to
   avoid inserting a synchronization stall, so those three values describe the preceding frame.

The tile-link allocation is bounded. If a pathological view exceeds it, the raster pass performs
an exact all-primitive scan for that output chunk; it never drops graph paths. Bounds covering at
most 1024 pixels use the direct lane. The `project/bin` timestamp consequently includes the
direct raster work for those small primitives, while `raster` measures the tiled lane.

Release measurements on
`ahlgren-human-omezarr-BLAZE_pancreas_disc_align-d2ab78f1`, retaining all eight visible graph
alternatives, used 200x140 lossy interaction previews and unseen camera steps of 3/11 degrees.
After the first socket frame, the final deployed build's seven camera poses had a 23.05 ms median
end-to-end time (21.87--23.63 ms) and 21.01--22.78 ms server render time. Warm revision
preparation was 0.029--0.033 ms. Stable graph stages measured 0.68--0.77 ms for
projection/bin/direct raster and 0.031--0.037 ms for the tiled raster; graph resolve was
5.99--10.21 ms. The tiled-only intermediate implementation took a 57.1 ms median over the same
seven poses, including roughly 30--49 ms of graph raster, so the hybrid cut that sequence by about
2.5x without hiding or sampling paths. The first cold frame still pays about 1.4 s to discover and
bind all eight graph layers; that is revision construction rather than per-rotation rendering.

The focused real-Vulkan regression renders both lanes, requires visible graph-colored pixels
before and after a camera change, and reuses the same immutable packet identity. The portable
regression separately pins shared prepared geometry and metadata across frame clones; protocol
tests pin all 24 timing floats and reject old wire versions.

## Open post-refactor performance regression and API review

The 3D renderer may have become slower after the physical/ownership refactor. Treat that as a
measured regression until disproved: architectural cleanliness is not allowed to add repeated
scene construction, cloning, allocation, synchronization or translation to the per-camera hot
path. Restoring and then improving interactive speed is part of this plan, and renderer APIs may
be redesigned when their ownership shape prevents a zero-copy persistent path.

### Establish the regression, not an anecdote

- [x] Embed an exact build revision/profile identifier in the benchmark/server report. Binary
      timestamps and the nearest Git commit are useful context but are not sufficient provenance
      for a durable regression gate.
- [ ] Run the same release binaries, server configuration, viewport sizes and camera traces on a
      pre-refactor checkpoint and current `main`. Record cold open, first useful preview, warm
      repeated camera, camera burst, settled final and tab-away/tab-back separately.
- [ ] Cover representative scene classes: one scalar volume, multi-channel/multi-image volume,
      isosurface, categorical labels as volume/surface, graph annotations, object points and a
      combined scene. Include datasets that previously established the published Palace numbers.
- [ ] Record end-to-end pointer-to-presentation plus admission, queue, dataset/session lookup,
      plan, scene preparation, source/residency, GPU dispatch, resolve/readback, overlay, encode,
      packaging, wire, browser decode and presentation. Report p50/p95/max and frames actually
      presented, not only renderer medians.
- [ ] Add allocation/copy counters for prepared-scene cloning, annotation/label packets, camera
      requests, RGBA/depth buffers and socket packaging. Count cache/graph lookup hits and GPU
      uploads by semantic revision.
- [ ] Use profiling/flamegraphs on the confirmed slow cases. Do not attribute the regression to an
      abstraction or GPU stage without phase evidence.

Measurement in progress, 2026-11-02: the retained release binary was built on 2026-10-31, nearest
to source checkpoint `2c4551e`, but does not embed a commit identity and is therefore recorded as a
candidate pre-refactor baseline rather than a proven commit build. On
`ahlgren_5a_flat_down_weighted.ome.zarr`, one scalar channel, 500x350 lossless interactive frames
and a five-unit orbit step, its first cold frame was 481 ms wall / 420 ms render. After scene and
source residency, six warm frames had 18.79 ms median wall (21.11 ms p95) and 17.55 ms median
render (19.75 ms p95). Median warm phases were 0.03 ms scene lookup, 0.41 ms session, 0.11 ms
annotation projection, 0.84 ms overlay preparation, 12.08 ms Palace worker / 9.50 ms resolve, and
3.37 ms lossless WebP. Its missing embedded revision prevents treating it as a durable automated
gate, but the same retained binary was used for the matched comparison below.

The matched current comparison now confirms a regression for this scalar-volume case. A longer
warm trace used 25 cameras at a two-unit orbit step and excluded the first frame. The retained
binary measured 17.94 ms wall p50 / 20.44 ms p95 and 16.74 / 19.26 ms render. The current release
tree at `0326adb` + `ae3b33c` + `684395c` measured 24.43 / 36.74 ms wall and 21.64 / 33.54 ms
render: respectively 36% / 80% and 29% / 74% slower. Median session admission increased from
0.41 to 2.26 ms, and render time not attributed to scene lookup, annotation projection, Palace,
CPU overlay or encoding increased from 1.86 to 5.44 ms. Palace itself increased more modestly at
the median (11.04 to 12.50 ms), but its p95 increased from 13.89 to 25.75 ms. Encoding remained
near 3.4 ms.

Source inspection matches those phases. One socket camera currently checks source authority
before enqueue; admission then reopens/clones the session, acquires leases and resolves and
validates all layer authorities; presentation acquires leases and validates them again. Inside
rendering, the refactored `RenderScene` implementation independently calls `layer_channels()` for
visible-layer count, enabled-channel count and transformed-layer detection. Each call constructs
a full layer-summary vector and clones metadata, whereas the retained code constructed that vector
once. Native scalar selection and the render plan are also reconstructed for every camera even
though they are properties of the installed scene revision. These are the first optimization
targets; source correctness must be retained through one authoritative admission check or an
installed revision/lease handle, not several filesystem-derived checks per frame.

The first correction batch made `RenderScene` consume one coherent image-layer summary, retained
the admission read lease through frame transport, and removed redundant socket-side pre-render and
post-render authority scans. On the same 25-camera trace, current warm wall time fell from
24.43 / 36.74 ms p50/p95 to 18.17 / 23.91 ms, and render time from 21.64 / 33.54 ms to
15.23 / 18.16 ms. Unattributed render work fell from 5.44 to 1.56 ms median, below the retained
binary's 1.86 ms. Median Palace time returned to 11.03 ms. The remaining median wall difference
from the retained binary is almost entirely admission: 1.84 ms versus 0.41 ms, so the next batch
caches the installed scene's source session and validates its typed source authorities directly
under one retained lease rather than recreating display-layer summaries for every camera.

That second batch reduced warm session admission to 0.15 ms median (better than the retained
binary's 0.41 ms) by sharing the installed immutable `LocalSession` behind `Arc`, cloning it only
for cold scene preparation, and validating the installed `LayerSourceAuthority` values directly.
Two repeated 25-camera traces measured 17.76 and 15.33 ms median wall time, versus 17.94 ms for the
retained binary. Median render time was 16.80 and 13.87 ms, versus 16.74 ms retained. The original
post-refactor host regression is therefore recovered. Tail latency is still variable: wall p95 was
31.79 ms in one repeat and 21.53 ms in the next, with the excess entirely in Palace
resolve/readback (GPU p95 24.96 and 17.01 ms). It no longer correlates with session admission,
scene lookup, planning or encoding, and remains a separate GPU/readback outlier investigation.

Both frame benchmark clients now emit a versioned `provenance` record containing the complete
viewport/camera trace/request configuration and its canonical SHA-256, the release profile, the
benchmark source hashes and Git context, and an exact server identity. Pass `--server-binary` to
hash the deployed executable (preferred for retained binaries) or `--server-build-id`/`ROZT_BUILD_ID`
for a build-system revision. A report made without either remains usable for local timing but is
explicitly marked `durableComparison: false`; the harness never guesses that a nearby checkout is
the binary serving a remote URL. Full WebSocket reports retain their historical array shape and
append one `benchmarkProvenance` record, while summary and HTTP reports expose `provenance` as a
top-level member.

Instrumentation batch `3b86988` / Palace `107e5d1` makes the remaining gates measurable without
adding fields to the production wire protocol. Installed scientific scenes retain both depth
variants of the renderer plan and immutable native label descriptors. Palace now counts physical
CPU-to-GPU copy commands and bytes at the transfer manager; the dedicated server worker attributes
their deltas and source-graph opens to the complete volume/label/world content-revision tuple. The
opt-in release allocation benchmark reads those counters around a warm camera. The socket owner now
retains one active interactive render and exactly one newest pending pose, replacing intermediate
pending poses rather than aborting every useful frame. Palace core/frame and server release checks
pass. The deterministic release scheduler regression passes for a sixty-pose burst: it presents
request 1, coalesces requests 2--59, presents request 60, then presents the newest settled request
61 in strictly increasing order. A live release run against the deployed Palace Vulkan server also
passed `--require-burst-cadence` for 60 interactive cameras followed by the newest full-resolution
settled frame. The opt-in hardware warm-counter gate also passes: camera-only rendering performs
zero scene/plan/overlay allocations, zero metadata reads, and zero immutable-content uploads.

### Hot-path ownership/API target

If measurement shows that the refactored API repeats work, replace it with an explicit persistent
renderer contract:

- `PreparedSceneHandle` is immutable, revisioned and installed once into the thread-affine Palace
  service. It owns or shares source graphs, volume/label resources, transforms, transfer state and
  immutable overlay packets.
- `SceneUpdate` changes only revisioned resources that actually changed. Camera motion never
  rebuilds a `PreparedScientificScene`, reruns backend capability planning, hashes metadata or
  clones large maps/vectors.
- `CameraFrameRequest` contains only scene handle, camera, viewport, intent/deadline, request and
  stream generations, and requested attachments.
- `FrameResult` returns typed pooled binary attachments and phase telemetry. Route/socket adapters
  encode the envelope without another full-frame copy or converting through a portable/Tauri
  representation.
- Planning and backend selection occur when a scene revision is installed, not for each camera.
  Per-frame validation checks only handle/generation/deadline invariants.
- Palace thread affinity, latest-camera admission and GPU-only hidden refinement remain owned by
  one service. New traits may define cold/control-plane capabilities, but the frame loop must use a
  concrete or monomorphized call path without dynamic dispatch per ray, voxel, primitive or pixel.
- Readback, encoder and wire buffers come from bounded reusable pools whose lease lifetime is
  explicit. Pool waits are timed and cannot silently serialize unrelated sessions.
- Browser and server renderers may implement the same semantic scene/camera contract while owning
  different prepared handles; they need not share an inefficient lowest-common-denominator object.

This API redesign is conditional on evidence, but compatibility wrappers must not remain on the
interactive path merely to preserve an internal pre-refactor call signature.

### Optimization work after ownership is correct

- [ ] Eliminate every camera-invariant allocation, hash, metadata parse, graph expansion, page
      packing and pipeline lookup from warm camera frames.
- [ ] Verify that annotations, labels, objects and volume sources are uploaded once per content
      revision and that selection/style-only changes update compact state rather than full geometry.
- [ ] Overlap safe CPU preparation/encoding with GPU execution and use asynchronous readback rings;
      never add an implicit device-wide wait to simplify ownership.
- [ ] Reuse encoded/output allocations and write Palace readback directly into the encoder input
      layout where supported.
- [ ] Bound refinement by useful progress and current interaction intent. Superseded work may warm
      residency but must not consume visible encode/readback work or starve the newest camera.
- [ ] Audit tab suspension/resume so persistent prepared scenes and GPU resources are retained under
      the configured budget and restored by exact revision rather than rebuilt unnecessarily.
- [ ] Optimize multi-source and overlay composition on the GPU without hiding, sampling or dropping
      content. Any adaptive preview changes resolution/deadline only under the existing explicit
      quality contract and always converges to the same settled pixels.

### Performance and correctness gates

- [x] Restore at least the published known-good simple-volume warm-interaction range (normally
      11–17 ms end to end, with the existing representative 500x350 gate no worse than its 21.8 ms
      historical median) before accepting new architectural overhead.
- [ ] Define per-scene p50/p95 budgets from the pre-refactor comparison and make the hardware Vulkan
      benchmark fail on a statistically meaningful regression; retain phase values in artifacts.
- [ ] Require byte-identical settled output and equivalent depth/picking for every optimization.
      Interactive preview may differ only through already-declared resolution/deadline policy.
- [ ] A camera-only request performs zero source metadata reads, zero scene-plan reconstruction,
      zero immutable overlay expansion and zero volume/label content upload on a warm revision.
- [ ] A sixty-camera burst presents useful monotonic frames at the adaptive target rate, then one
      full-quality newest-camera final; it does not render/encode every intermediate camera or
      discard every completed active frame.
- [ ] Telemetry must distinguish renderer cost from queue, transfer, browser decode and
      presentation so a protocol improvement cannot be misreported as a GPU improvement.

Completion requires both a faster measured interaction path and an API in which the persistent
scene/camera split makes accidental per-frame reconstruction difficult to express.

## Implementation stages

- [x] Persistent Palace frame API and cached source graphs.
- [x] Dedicated thread-affine Palace server worker.
- [x] NGFF 0.5 discovery and auxiliary-directory-safe pyramid opening.
- [x] Multi-chunk color/depth readback with paired dimensions.
- [x] Narrow capability gate and preferred native route for eligible scenes.
- [x] ROZT scalar transfer/depth semantics on the native route.
- [x] Explicit preview/final result and generation-aware refinement scheduling.
- [x] Palace-native interactive deadlines instead of unbounded refinement of stale cameras.
- [x] Server-owned convergence with GPU-only hidden refinement and newest-camera cancellation.
- [x] Demand-driven depth readback and explicit colour/depth transport.
- [x] Configurable Palace CPU/GPU budgets and bounded dataset graph eviction.
- [x] Native phase timing in HTTP `Server-Timing` and detailed socket telemetry: session, queue,
  source/open, graph, GPU resolve/readback, hidden refinement, overlays, encode, packaging and
  transport byte counts.
- [x] Native Palace Vulkan annotation compositor with a typed thirteen-word
  point/segment/triangle contract. It consumes the raycaster's chunk-private padded depth state;
  marker overlays retain a correctness-preserving fallback.
- [x] Persistent physical graph packet and Palace Vulkan projection/raster/volume-depth resolve.
  Immutable expanded geometry and annotation metadata are shared by revision across frame clones;
  camera changes upload only camera state and do not rebuild graph geometry.
- [x] Socket-revision prepared-scene cache shared by all camera jobs in that revision.
- [x] Hybrid direct/tiled Vulkan graph projection, clipping and raster with an exact overflow
  fallback; no path-count cutoff or visual sampling.
- [x] Persistent graph GPU record buffers with camera-only updates and graph-free hidden
  refinement passes.
- [x] Separate CPU preparation and GPU project/bin, raster and resolve instrumentation in binary
  protocol v5 and `Server-Timing`.
- [x] Native Palace scalar isosurface mode with progressive crossing state and two-sided shading.
- [x] Native Palace route preserves projected annotations and selected/all categorical label
  volumes in Vulkan, and object/track overlays through the renderer-owned CPU depth fallback.
- [x] Proper worker shutdown: the last server handle sends an explicit sentinel and joins the
  Palace thread, so Vulkan destruction cannot race process or test teardown.
- [x] Native Palace ordered multi-channel and multi-image scene composition for one through four
  compatible-pyramid sources, including independent proper-rigid image transforms and a physical
  union ray box. Differing pyramid geometries remain on the exact portable route rather than being
  silently approximated.
- [x] Native label-volume/surface integration in the same depth/compositing path. Immutable dense
  categorical indices and palettes are shared across frame clones and uploaded under explicit
  process-lifetime content identities. A GPU DDA pass supports filled or surface-only, shaded or
  flat labels, rigid placement, multiple masks and volume-boundary policy. It consumes Palace's
  private physical volume depth and keeps per-frame mask depth on-device, so mask-only scenes no
  longer read depth back or traverse every pixel on the CPU. The focused Vulkan gate requires the
  GPU and CPU compositors to produce byte-identical PNGs. Repeated runs of its 64x48
  shaded-surface fixture put the prewarmed GPU path at 5.4-7.0 ms with zero overlay time versus
  about 7.4 ms Palace plus 15-17 ms CPU overlay; the benefit grows with pane and occupied-mask
  size.
- [x] Native object-point integration using a two-stage GPU sphere compositor. One invocation per
  marker atomically records the nearest covered sphere surface and one invocation per pixel
  resolves it against Palace physical depth, avoiding the generic `pixels × markers` cost. The
  shader is prewarmed and a focused Vulkan gate requires byte-identical output to the CPU path.
  After deployment, the unchanged single-volume performance gate at 500x350 measured 12-32 ms
  end-to-end while rotating (21.8 ms median), including 10.4 ms median in the Palace worker and
  2.7 ms median WebP encoding. Warm repeat frames were normally 11-15 ms end-to-end; an occasional
  readback-buffer wait remains visible as an outlier and is retained in telemetry rather than
  hidden by the median.
- [x] High-rate camera presentation without starvation. The server keeps only the newest pending
  pose but publishes an already-running interactive pass when it completes; the browser accepts
  such frames only in increasing request-id order. Slow and fast rotation therefore use the same
  bounded Palace work, while fast input no longer discards every render at the presentation edge.
  Preview adaptation targets a measured 75 ms end-to-end service interval (10--15 fps), learns
  from superseded monotonic frames instead of ignoring overload evidence, and restores a
  full-resolution settled frame after interaction.
- [ ] Shared renderer-owned depth for display, picking, and landmarks on every backend.
- [ ] Persistent WGPU dynamic buffers and shader-generated server rays. Scene and annotation
  pipelines are compiled once per server-owned recorder, and immutable scalar pages use a
  bounded 64 MiB GPU upload LRU keyed by shared page storage rather than reusable owner tags.
  Both survive convergence passes, repeat frames, cloned session handles, and separate dataset
  tabs. Per-frame scene metadata, output/readback, request tables, and the large CPU-generated ray
  table remain to migrate.
- [x] Phase-aware cold/warm/navigation benchmark command and optional route/median regression
  thresholds (`scripts/benchmark_frame_server.py`).
- [x] Bandwidth-aware interactive presentation. Binary protocol v5 retains the fixed 88-byte
  camera command while assigning one formerly reserved byte to a validated WebP quality. The
  browser jointly adapts preview scale and quality from measured server, delivery and encode
  costs, permits a lossless-to-lossy trial only on a delivery-bound link, and returns to lossless
  when encode cost is not repaid. Settled/final frames remain lossless.
- [x] Refinement checkpoints stay server-side after the first preview. GPU convergence continues,
  but periodic images the browser intentionally discarded are no longer encoded or transferred;
  the next image is the converged final frame.
- [x] Typed browser transport accounting groups volume-frame bytes by codec, progress and final
  disposition (presented, superseded, discarded or cached) and reports effective throughput.

## Correctness gates

- Display and picking consume the same renderer-owned depth attachment.
- Backend selection is reported in `Server-Timing`.
- No backend may silently discard a visible layer, enabled channel, label volume, isosurface, or
  placement.
- A pane wider than Palace's 512-pixel output chunk must stitch every depth chunk into one frame.
- NGFF 0.5 pyramids with unrelated auxiliary directories must open through declared paths.
- Warm rendering must preserve pixels and transfer settings; caching may change time, never scene
  identity.
