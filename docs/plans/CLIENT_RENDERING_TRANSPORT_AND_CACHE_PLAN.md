# Client rendering, transport, and cache overhaul

> Corrective follow-up: `docs/design/RETAINED_2D_RENDERER_REDESIGN.md` records the retained-scene,
> upload-budget, shared-context, and optional typed-worker redesign which replaced the earlier
> immediate-mode implementation. `docs/audits/RETAINED_2D_RENDERER_ACCEPTANCE.md` is the current evidence
> ledger; this document continues to own the end-to-end transport/cache architecture.

## Implementation status (2026-11-04)

Implemented and deployed. Interactive XY/XZ/YZ panes use one retained Rust/WebGL2 workspace
compositor, scheduler, upload queue and GPU residency authority; analysis-image panes use the same
typed surface and renderer stack in their analysis workspace. Display recipes are shader state
rather than server-rendered image URLs. Source chunks use the bounded, revision-aware
`ChunkCache`, including in-flight request deduplication, LRU eviction, visible-resource pinning,
and telemetry, and browser 3D consumes the same decoded cache. Raw label tiles preserve 64-bit
identities and are composited by the same renderer with transparent background ID zero, outlines,
hover, and selection state. High-volume object and track primitives are retained GPU buffers.

Server 3D now installs immutable scene revisions and sends small typed camera messages plus
binary frame responses on the WebSocket. Variable scene control data uses named MessagePack in
the shared protocol crate; encoded WebP bytes remain an opaque payload. The browser rejects stale
request/view/scene generations before decoding and presents `ImageBitmap`s through a persistent
canvas while retaining the last correct frame. Interactive orthogonal panes no longer use the
legacy PNG/bootstrap or DOM-tile presentation paths; retained encoded-image routes are for
exports, thumbnails, movies, compatibility APIs, and their explicit tests only.

Release verification covered shared-protocol round trips and malformed envelopes, access policy,
native and WASM compilation, raw source and 64-bit label responses, a headless WebGL2 render of a
real dataset, and a complete binary Palace-Vulkan preview/final exchange. The deployed server is
served through `scripts/serve-teresa.sh` on `0.0.0.0:9876`.

Open reliability follow-up (reported 2026-11-02): initial loading can briefly report a fetch error
for `2079_merged_registered`, and multiple datasets can report `shared source chunk fetch ended
without inserting chunk …`. The startup/single-flight correction below remains open.

Open 3D performance follow-up: interactive server rendering may have regressed during the module
and ownership refactor. `docs/plans/PALACE_RENDERING_OVERHAUL.md` now owns the cross-check against pre-refactor
release builds, full phase/allocation telemetry, optimization work and a possible persistent-scene
API redesign. This client plan retains the end-to-end transport/presentation portion of that gate.

## Objective

ROZT must have one explicit, bounded, revision-aware client data/cache model and renderer-owned
presentation for both 2D and 3D. Interactive display must not depend on Base64 image fields,
`data:` URLs, replacement `<img>` elements, or the browser HTTP cache retaining resources that
ROZT merely remembers by URL.

The target architecture is:

- **2D:** required WebGL2 renderer using raw intensity and label data. Windowing, inversion,
  gamma, channel colour, opacity, channel compositing, label colour, outlines, hover and selection
  all happen in the browser. There is no Canvas or DOM-image fallback renderer.
- **Server 3D:** Palace/Vulkan continues to render volume frames. A versioned binary WebSocket
  protocol carries encoded image bytes without JSON or Base64. A persistent canvas presents
  decoded `ImageBitmap`s and rejects stale generations before decoding.
- **Browser 3D:** the existing WebGPU renderer consumes the same decoded source-chunk cache as
  2D. WebGL2 and WebGPU have separate GPU allocations but not separate downloads or decoded CPU
  copies.

Low-frequency catalog, job, annotation, and settings APIs may remain JSON. The prohibition here
is against JSON/Base64 in high-frequency rendering and bulk-pixel paths, where it creates large
strings, extra copies, and contractual duplication.

## Current problems to remove

1. Server 3D embeds WebP/PNG bytes as Base64 in JSON, constructs a `data:` URL, and replaces an
   `<img>` source for every visible frame.
2. The orthogonal bootstrap embeds three Base64 PNGs in one JSON response.
3. Routine 2D uses server-composited PNG tile URLs. Changing a channel window, colour, inversion,
   or opacity changes the rendering recipe and asks the server to render pixels again.
4. `DatasetResourcePool.loaded_tiles` remembers only URLs whose `<img>` once emitted `load`. It
   retains neither encoded bytes nor decoded pixels. Treating this set as availability implicitly
   relies on the browser HTTP cache and can reveal an evicted image before it reloads.
5. DOM image layers make lifecycle, cancellation, memory limits, atomic presentation, and sharing
   across panes implicit browser behaviour rather than ROZT invariants.
6. Every camera request currently repeats a large scene description. Rust exists on both ends,
   but the hot path still pays for text serialization and parsing.

## Architectural invariants

1. A visible pane is identified by `(dataset revision, scene revision, view generation)`.
2. Older generations may populate immutable caches but can never change current presentation.
3. A cache hit means ROZT owns a usable byte buffer, decoded chunk, bitmap, or GPU resource. A
   remembered URL is not a cache hit.
4. All caches have explicit byte budgets, pin resources used by visible panes, and evict unpinned
   least-recently-used entries.
5. Contrast, brightness/window, inversion, gamma, channel colour, opacity, and ordinary channel
   visibility changes perform no image-data network request.
6. A missing replacement never clears the last correct presentation. Progressive updates may
   reveal only data belonging to the current semantic generation.
7. One immutable source identity cannot refer to different bytes. Dataset replacement creates a
8. High-frequency binary messages are defined once in the shared Rust protocol crate and tested
   with golden byte sequences. Native and WASM code do not maintain hand-written parallel field
   names.
9. HTTP caching is an optional lower-level accelerator. Correctness and ROZT cache accounting do
   not depend on it.

## Shared source and cache model

### Immutable identity

Source chunks use a typed key containing at least:

```text
dataset id + source revision
array/layer id
timepoint and channel selection
pyramid level
chunk coordinate
stored element type and decoding contract revision
```

Display recipes are deliberately absent. Label identity-map revisions are included only for
derived label representations; raw immutable label chunks retain their source revision key.

### Cache layers

1. **Encoded response cache:** optional, small, and useful only when decoding is expensive.
2. **Decoded CPU chunk cache:** authoritative shared cache for all 2D panes, analysis image panes,
   and browser WebGPU 3D. It stores typed source values, not display RGBA.
3. **WebGL2 resource cache:** textures/atlases derived from decoded chunks, shared by 2D panes in
   one GL ownership context. It has an independent GPU byte budget.
4. **WebGPU resource cache:** browser-3D pages/textures derived from the same CPU entries.
5. **Server caches:** decoded Zarr chunks and Palace CPU/GPU residency remain useful but are not
   confused with client availability.

Concurrent requests for the same key share one future. Cancellation releases a consumer; it does
not cancel a fetch still required by another pane. Visible and near-viewport entries are pinned.
Cache telemetry reports bytes, entries, hits, misses, in-flight requests, evictions, and pinned
bytes per layer.

## Binary rendering protocol

### Framing

Use one binary WebSocket message per logical message. Do not send metadata and its pixels as two
messages. Every message starts with a small explicitly encoded little-endian envelope:

```text
magic "ROZT" | protocol version | message kind | flags
request id | session/view generation | header length | payload length
kind-specific header | opaque payload bytes
```

Lengths and dimensions are bounds-checked before allocation. Unknown versions or kinds receive a
typed protocol error. A maximum payload is enforced on both sides.

High-rate fixed-shape messages use explicit field encoding. Variable control structures use a
shared Serde type encoded as named MessagePack inside the envelope. Named fields are required
because the application scene DTOs deliberately omit optional/default fields in other APIs; a
positional codec would shift subsequent values and make that schema evolution unsafe. Raw
image/chunk bytes are appended unchanged and are never copied into the serializer. Avoid `rkyv`
and schema-codegen systems here: the envelope is small, validation and version evolution matter
more than zero-copy traversal of a complex object graph.

### Scene and camera separation

Do not resend the complete scene for every pointer event:

1. `SetVolumeScene` registers a typed scene under a monotonically increasing scene revision.
2. `RenderVolume` contains only scene revision, camera, focus, output extent, render intent, and
   request/generation identity.
3. Changing layers/LUTs/overlays installs a new scene revision before requesting its frame.
4. The server rejects an unknown scene revision rather than silently using mutable session state.

The socket maintains latest-request-wins admission per user session. The browser coalesces pointer
events to one camera request per animation frame but does not wait for a reply before sending a
newer pose.

### Server-3D response

The response header contains request/generation, scene revision, dimensions, codec enum,
preview/final state, and compact timing/cache telemetry. The payload is the encoded colour image;
an optional depth attachment has an explicit offset and length.

Lossless WebP remains the default settled codec. Interactive lossy WebP is admitted only if a
measured end-to-end benchmark shows a material improvement at the actual preview sizes. Codec
choice is protocol metadata, not a MIME string contract.

The WASM client checks request, scene, and view generations before allocating a Blob or decoding.
It decodes current frames with `createImageBitmap`, draws to a persistent back canvas, and swaps
presentation atomically. Bitmap/canvas resources are explicitly closed or released. The previous
correct front canvas remains visible during rendering, transfer, decoding, and stale replies.

## WebGL2 2D renderer

### Data path

The primary path consumes raw source chunks through the existing binary chunk route, extended
where necessary for every supported OME-Zarr element/compression type. The server may expose a
raw plane-block endpoint only when storage layout makes client assembly pathologically wasteful;
such a response contains typed source values and stable source identity, never display colour.

XY, XZ, and YZ use the same underlying 3D chunk keys. Plane extraction and staging happen in
WASM from cached typed chunks. Thus loading an orthogonal plane benefits the other planes and
browser 3D instead of generating unrelated PNG caches.

Pyramid selection uses projected source-pixel size and pane physical resolution. It requests the
finest level that contributes visible information, with hysteresis around level boundaries to
prevent oscillation. A near-viewport margin is prefetched without delaying visible chunks.

### Texture representation

- `uint8`, `uint16`, `uint32`, and `float32` source values remain typed through upload.
- Integer/float textures and shader conversion preserve the source range. Unsupported filtered
  integer formats use explicit shader sampling or a documented staging conversion, never silent
  normalization.
- Texture atlases/pages have guarded borders where interpolation requires them.
- Atlas allocations are stable across navigation and updated with `texSubImage*` rather than
  recreated per frame.
- Uploads are associated with immutable chunk keys and the current view generation.

### Shader responsibilities

The intensity compositor receives per-channel uniforms or a compact uniform texture for:

- enabled state;
- black/white window;
- inversion;
- gamma when exposed;
- RGB colour and opacity;
- additive/defined blend semantics.

Changing these values updates uniforms and redraws on the next animation frame with zero network
traffic and zero source-cache invalidation. More enabled channels than one pass supports are
handled by bounded multipass composition into a reusable framebuffer.

Labels use integer identity textures. Shader passes provide palette/domain colouring, background
ID zero transparency, opacity, outlines, hover borders, selected thick borders, and toggled/gated
visibility. Selection does not create one draw call per object.

Annotations and object overlays use retained GPU buffers/canvas-independent WebGL geometry. Their
screen transforms derive from the same pane camera matrix as image data, preventing temporary
misregistration during pan, zoom, cut, or layout changes.

### Presentation state machine

Each pane owns:

- `desired`: exact dataset/source/plane/cut/time/level and camera state;
- `generation`: monotonically increasing request generation;
- `available`: desired source chunks currently usable;
- `front`: last correct framebuffer and its semantic identity;
- `back`: current-generation framebuffer under construction.

Pan and zoom immediately reproject the front framebuffer. As current-generation chunks arrive,
the back framebuffer redraws progressively. A semantic change such as cut/timepoint never mixes
old and new source values: the front remains visible until the back meets a defined coverage
threshold, then swaps atomically. Pyramid transitions may cross-fade only when both represent the
same semantic plane. Stale completions may warm caches but cannot modify `back` or `front`.

This state machine supersedes `docs/design/TILE_RENDER_STATE_MACHINE.md` where that document treats a
previously loaded URL as decoded data.

### Startup and shared-source fetch reliability follow-up

The raw-plane and volume chunk paths currently pass only an optional HTTP status into
`PlaneRetryState`, and that policy retries only status 429. A browser transport failure has no
status and is therefore terminal on its first occurrence. In addition, a waiter on a shared source
chunk receives only a Boolean completion result. If the owning fetch fails, the waiter reports the
secondary `shared source chunk fetch ended without inserting chunk …` message, loses the original
typed cause and has no defined transition to become a new owner. This affects multiple datasets and
is not a dataset-specific workaround.

Required correction:

- [ ] Reproduce and record which initial/shared requests fail, starting with
      `2079_merged_registered`; retain route, typed error class, source/chunk identity, request
      generation and elapsed phase in diagnostics without placing noisy details in the ordinary UI.
- [x] Replace `retry_delay(Option<u16>)` with a typed retry classification owned by transport:
      retry browser/network transport failures and explicitly transient HTTP statuses such as 408,
      425, 429, 502, 503 and 504; do not retry contract, decode, authorization, not-found or
      deterministic validation failures.
- [x] Make the shared cache's single-flight state publish a typed terminal outcome (`Ready`,
      `RetryableFailure`, `PermanentFailure`, or cancellation/supersession) rather than a Boolean.
      All waiters receive the original failure class without parsing an error string.
- [x] Define ownership recovery: after a retryable owner failure, exactly one admitted waiter may
      atomically claim the missing chunk and retry while the others keep waiting. A failed or
      cancelled claim must never remain permanently in flight or produce a false cache hit.
- [x] Use bounded exponential backoff with jitter and cancellation. A superseded dataset/tab/pane
      generation stops retrying immediately, and retry retains the same semantic request identity
      rather than creating competing startup loads.
- [x] Keep the last valid framebuffer when refresh fails. During first load, show a concise
      `Loading — retrying…` state instead of a terminal pane error until the bounded policy is
      exhausted. After exhaustion, show the original actionable failure, not the secondary shared
      fetch symptom.
- [x] Add headless tests for owner-failure/waiter takeover, several waiters with exactly one new
      owner, transport-failure-then-success, transient-status-then-success, permanent failure
      without retry, cancellation during backoff, stale completion after tab replacement and claim
      cleanup under cache eviction.
- [ ] Add browser regressions opening several representative datasets from empty caches while the
      first source request is deliberately failed once. Every pane must recover without manual
      interaction or reload, and no `shared source chunk fetch ended…` message may escape for a
      retryable underlying failure.

Acceptance: a one-off transport/owner failure is visible only as a temporary loading indicator;
deterministic failures surface promptly with their original cause; retries cannot resurrect stale
dataset state, duplicate a source request, or leave a cache claim permanently in flight.

### WebGL ownership

The alternatives, costs, and reversal criteria are evaluated in
`docs/design/RETAINED_2D_RENDERER_REDESIGN.md` under “Evaluated alternatives and decision.” In particular,
this does not mean one canvas for every renderer.

Use one retained WebGL2 canvas/context for every compatible 2D pane in a viewer workspace,
coordinated by one typed renderer service and one frame scheduler. Pane rectangles are typed
viewport/scissor state published by the atomic workspace layout; DOM pane elements remain input and
chrome surfaces. Panes share decoded CPU and GPU resource authority, so an identical immutable
resource is uploaded only once. Browser WebGPU 3D remains a separate canvas under the same layout
authority because WebGL2 and WebGPU cannot share one canvas without a copying bridge.

Each pane has camera and semantic front/building state, not an independent source cache. Context
loss discards the workspace GPU cache and rebuilds it once from authoritative decoded CPU resources.
If WebGL2 is unavailable, show a clear unsupported-browser message rather than adding a second
renderer path.

## Removal and migration

Migration is staged but does not leave permanent duplicate renderers:

1. Introduce and test shared cache identities, byte budgets, in-flight deduplication, and
   generation tokens without changing presentation.
2. Add the WebGL2 intensity renderer for one pane using raw chunks; verify all numeric types and
   client-side LUT behaviour.
3. Add shared XY/XZ/YZ plane assembly, progressive state, and multi-pane resource sharing.
4. Move label, annotation, object, hover, and selection compositing to WebGL2.
5. Move analysis image panes onto the same renderer/cache with their reduced tool surface.
6. Remove routine server-composited intensity/label `<img>` tile presentation,
   `DatasetResource.loaded_tiles`, and recipe-dependent pixel URLs from interactive use. Retain
   server image generation only for exports, thumbnails, compatibility APIs, and tests that
   explicitly require an encoded image.
7. Add the versioned binary socket envelope and scene registration.
8. Move server-3D presentation from Base64/`data:` `<img>` to binary WebP plus persistent canvas.
9. Remove Base64 frame and orthogonal pixel fields after all callers migrate; no backwards
   compatibility is required for this internal protocol.
10. Remove the three-PNG orthogonal bootstrap. Bootstrap returns metadata/source descriptors;
    WebGL2 requests raw chunks and produces the first visible planes progressively.
11. Unify cache telemetry and expose concise diagnostics without placing implementation detail in
    the ordinary UI.

During migration, a feature switch may select old versus new code for development comparison,
but production has one 2D renderer when the migration completes.

### Bandwidth refinement (2026-11-03)

- Normal zoom retains the compact `RZC1` full-plane storage-chunk contract. When one storage
  chunk would overfetch the visible source rectangle by more than fourfold, the client instead
  requests intersecting, fixed 128×128 chunk-relative transport regions. Fixed coordinates make
  nearby pans reuse cache entries; the server crops from its decoded 3-D chunk cache, so this
  reduces wire bytes without adding disk reads or changing scalar values.
- A cropped request admits the unique full decoded chunks and the actual cropped response
  separately. Repeating one storage coordinate for several transport regions cannot multiply the
  decoded-byte charge or be mistaken for a 64 MiB full-plane response.
- Source-plan results are immutable under their authority key. A successful response is installed
  in the shared single-flight cache before a superseded pane subscriber exits, preventing pane
  startup/reconciliation from repeating an identical plan request.
- Binary label tiles use the smallest lossless v5 encoding per tile: raw `u64`, row-bounded RLE,
  or a palette with bit-packed indices. The envelope remains strictly versioned and malformed,
  non-canonical, or out-of-range runs/indices are rejected before texture upload.

## Verification and performance gates

Testing should be proportional and batched. The implementation is not held up by exhaustive GUI
testing, but each stage must establish these contracts:

- Golden binary protocol encode/decode tests in native Rust and WASM-compatible code.
- Malformed length/version/fuzz-style boundary cases fail before allocation or decode.
- WebGL2 synthetic fixtures cover `uint8`, 12/16-bit-in-`uint16`, `uint32`, `float32`, multiple
  channels, inversion, nontrivial windows, opacity, and label ID zero.
- A stale generation cannot alter the presented framebuffer; cache eviction cannot produce a
  false hit; context reconstruction draws from CPU cache.
- Repeated panes and tabs request a source chunk once and share its decoded CPU entry.
- Contrast/colour/inversion changes generate no image-data request and present within the next
  animation frame on a warm pane.
- Warm 2D pan/zoom remains responsive at display refresh rate while missing data fills
  progressively, without black flashes or wrong-cut tiles.
- Warm server-3D interaction continues to render locally in roughly the measured 12–17 ms range
  at the representative preview size; transport/presentation no longer inserts Base64 or an
  `<img>` lifecycle.
- Benchmarks report renderer, source acquisition, decode, upload, draw, readback, encode,
  transfer, browser decode, and presentation separately. A codec or cache change is accepted on
  end-to-end results, not compressed size alone.
- Memory stress verifies both CPU and GPU byte budgets and visible-resource pinning.

## Completion criteria

This plan is complete when:

1. All interactive 2D panes use the shared WebGL2 renderer and raw source cache.
2. Display-only channel and label styling is instantaneous and server-independent.
3. Browser HTTP-cache eviction cannot cause a false ROZT cache hit, blank committed frame, or
   incorrect tile.
4. Server-rendered 3D uses binary WebSocket frames and persistent canvas presentation with no
   Base64, `data:` URL, or per-frame `<img>` replacement.
5. High-frequency camera/scene messages use shared typed binary contracts rather than JSON.
6. XY/XZ/YZ, analysis panes, and browser 3D share decoded source chunks under bounded budgets.
7. Old interactive DOM-tile and Base64 orthogonal/frame paths are removed, not kept as hidden
   fallbacks.

