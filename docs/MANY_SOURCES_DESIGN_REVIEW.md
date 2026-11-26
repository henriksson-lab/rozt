# Many-source views: design review and plan

Status: 2026-11-25. Motivating views: the whole-organ layout v2d (`sv_ba4c3254...`, 41 instances
of 23 datasets) and its sidecar-free copy (`sv_555d77b6...`, 23 instances). Every source is a
688×800×648 u16 canvas (3 channels, 80 µm) holding one tissue piece; ~98 % of its level-0 chunks
are absent on disk (fill value 0). Measurements are in `docs/performance-many-instances.md`.

Three read-only reviews (2D instance path, 3D/Palace path, data model and transport) reached one
conclusion: **nothing in the pipeline knows where the empty space is**, so cost grows with
N × each volume's full chunk grid instead of screen size × actual content. Line references were
checked against the tree at the time of writing (newvolim `057ba5a`, palace-dev `89dd325`).

## Findings

### Data model and transport

- An all-zero `bspline_displacement_v1` sidecar made a layer "displaced": every v2d source took
  the warp path (full-resolution raw chunks, client warp boxes, displaced ray boxes in 3D).
  Fixed in `07efb52` (`LayerDeformation::displaces`).
- `/chunks` (`crates/newvolim-server/src/render/source_chunks.rs`, `read_words`) shipped every
  chunk as u32 words: 10.1 GB per v2d load, 98 % zeros (225 MB after gzip). Uniform chunks are a
  three-word record since `3339600`; the u16 → u32 widening remains (see "Remaining").
- Pixel requests are keyed by view session, render client/stream, layer instance and
  publication (`SceneChunksRequest`, `crates/newvolim-protocol/src/render/chunks.rs`), so the same
  bytes are not shareable across tabs, instances or HTTP caches.
- Validation and planning per request were O(layers) and allocation heavy (fixed in `a41271b`).
- Every restart republished all ~1,570 datasets, invalidating pinned shared views (fixed in
  `54dc24a`).

### 2D instance path (client)

- Plain-tile planning enumerates every chunk of each layer's grid that the cut and viewport touch,
  with no knowledge of storage (`crates/newvolim-ui/src/app/services/raw_plane_pipeline/mod.rs`,
  chunk loops around :790-880). 2,759 `source-chunks` requests per plain v2d load.
- Draw batching was quadratic with string clones (`plane_gl_renderer.rs`, `build_draw_batches`):
  ~70 s of main thread per load; the progressive merge was a linear scan per tile (mod.rs, then
  :369): ~40 s. Fixed in `d967325`.
- Warp path: 16 chunks per pass in layer order (`warp.rs:25`, the fetch at ~:432), whole 3D
  chunks fetched for a plane (×32 in XY, ×128 in XZ/YZ), crop and decode on the main thread.
- The raw-chunk (block) cache was fixed at 256 MiB for every profile (fixed in `4900d50`).
- A new cut cancelled the acquisition in flight, so slider scrubs presented nothing until the end
  (fixed in `0cab09d`, `6d0455d`).

### 3D / Palace

- Multi-source raycasting has no constant/empty brick table (`raycaster/mod.rs`: the
  `const_brick_table` path at :777/:1092 exists, but `raycast_multi*` at :810-1016 pass none);
  empty-space skipping only exists for one source (`raycaster.glsl` around :505-512).
  Every empty brick of every source is requested, uploaded and marched.
- When the live set exceeds the GPU cache, the executor stalls for five seconds
  (`runtime.rs` :683 "Execution appears to be stuck", :718 "made no progress for five seconds"),
  the frame fails, and the server rebuilds the renderer
  (`crates/newvolim-server/src/render/native/service.rs`, the panic/rebuild path around
  :285-319). The client keeps the coarse preview forever: no refinement, no usable pan.
- The preview budget has no deadline (`chunk_utils.rs:402`, `CompletePreview => None`).
- A missing brick ends sampling for that ray segment (`break` in `raycaster.glsl` around
  :559/:638) instead of using a resident coarser level.
- GPU cache growth budgets 160 MiB per source (`service.rs`, `gpu_cache_for_sources`): 23
  sources ask for 3.6 GiB, under the 4 GiB base, so it never grows, while the measured live set
  was 4.2-4.9 GiB.

## Plan

### Phase 1

1. Identity fields render undeformed; uniform-chunk record on `/chunks`. Done: `07efb52`,
   `3339600`.
2. Occupancy per (source, level, channel): a stored-chunk bitset and chunk bounds from a listing
   of the array (absent = fill), cached by revision, in the source plan (`SourcePlanLayer`).
   Done for 2D plain and warp planning: `e3640d1`. Still to do: per-instance culling by bounds
   before planning, the 3D scene plan, and Palace per-source empty brick tables.
3. Palace budget handling: coarsen instead of stall → error → rebuild; a real preview deadline;
   sample the finest resident coarser level instead of `break`. Committed in palace-dev
   (`e6b3142`, `f38799b`, `27e0053`, `1f71baa`, including per-source constant-brick tables from
   absent Zarr chunks), not deployed: a CPU-Vulkan integration run stalls with 256 MiB of 4 GiB in
   use. The coarser-level fallback is an extra pass over unfinished rays after a preview
   deadline, not a change to the main march.
4. Cheap wins: warp fetch centre-first across instances with a larger batch (done in `e3640d1`);
   keyed progressive merge and linear draw batching (done in `d967325`); instance culling by
   occupancy bounds (done in `f46e62b`). Not done: native u16 on `/chunks` (the client residency
   cache and browser 3D consume u32 words; with uniform records and occupancy the remaining
   payload is small) and warp decode/crop in the worker (identity fields no longer take the warp
   path).

### Phase 2

- A content-addressed, stateless `GET` chunk route keyed by (dataset, source revision, level,
  channel, chunk), without layer instance or view session, so bytes are shared across
  instances, tabs and HTTP caches. Implemented for 2D plain tiles (merged in `8e2e2e3`):
  `GET /v1/datasets/{canonical id}/content/{revision}/source-chunks/{level}/{channel}/{array timepoint}/{plane}/{cut}?chunks=x.y.z_…`
  (or `regions=x.y.z.u.v.w.h_…`), at most 64 entries in canonical ascending order, the same RZC1
  reply as `source-chunks`, `Cache-Control: private, max-age=31536000, immutable`, a strong ETag
  and 304 on `If-None-Match`; a stale revision is 409. The source plan carries each layer's
  `arrayTimepoint`; plans without it keep the POST. The revision token is the full source
  revision (`dataset-vN.zarr-metadata-sha256:…`): an in-place rewrite of chunk bytes republishes
  the dataset (new counter), so immutable browser caches cannot serve stale pixels; counters are
  stable across restarts since `54dc24a`. `/chunks` (3D, warp) is unchanged.
- Plane-thick sub-box fetches for the warp path: request the voxel box around the cut plus the
  displacement bound instead of whole chunks. Built and measured 2026-11-26 on branch
  `plane-thick-subbox` (optional per-chunk `subBoxes` on `/chunks`, adaptive client), not
  merged: on the 9-instance view the first load fetches 2.9× fewer bytes and completes ~1.1 s
  sooner, but a 40-cut scrub then needs 14-28 requests where whole chunks need none
  (`docs/performance-many-instances.md`).
- Coarse-first acquisition across instances: a coarse level for the whole viewport first, then
  refinement ordered by screen area and distance to focus, independent of instance order.
  Evaluated 2026-11-26 and skipped for now: with occupancy, identity fields and the level-source
  cache, the 23- and 41-instance views fetch ~60 small requests and complete all 2D panes in
  3-9 s, with the first chunks requested ~2 s after navigation (after layer restore). A coarse
  pass would add requests without a visible gain.
- A scene of peer sources: no primary-owned session, no 32-channel cap, layers added and removed
  without rebuilding the session.
- A shared sparse brick atlas for 3D: one page table over all sources' non-empty bricks, so the
  GPU budget follows content, not N.

## Status log

See `docs/performance-many-instances.md` for measurements after each step.

### 2026-11-26, morning: bounds culling, source cap, refinement loop

- **Per-source bounds culling in 3D: tried, not adopted.** Palace got a box around each
  source's stored chunks, constant fill outside it and a ray box shrunk to the union. Images
  were unchanged; on lavapipe the slowest single pass dropped (1.6–1.7 s vs 2.7–4.6 s) but
  total GPU time rose 25–40 % and release→final was slower in both runs. None of the 23
  sources in the whole-organ view is empty, their tissue boxes cover much of the canvas, and
  the constant-brick tables already skip empty bricks. The attempt is kept as a diff in the
  session scratchpad; worth re-measuring on the real GPU only.
- **Source cap 32 → 64.** palace-dev `0ae50f4` raises `MAX_RAYCAST_CHANNELS` to 64 (it only
  bounds per-ray shader state; nothing binds per source) and keeps every source of a frame
  open instead of evicting at 32. newvolim `MAX_IMAGE_INSTANCES` and
  `MAX_ENABLED_IMAGE_CHANNELS` follow. Beyond 64 the design is a per-ray active-source list
  (slab-test every source box at ray start, keep the K crossed, size per-ray state by K).
- **Plane-thick warp fetches: measured, not merged** (branch `plane-thick-subbox`, see
  performance-many-instances.md).
- **Refinement fallback loop.** A failed first refinement pass now falls back to one settled
  render counted as a pass, so a second failure surfaces as an error instead of looping.
- **Deployed** newvolim `4728604` + palace-dev `0ae50f4` on 9876: 23-source view first final
  0.56 s after ready, release→final 1.8 s; both shared views load.
- **Not done:** shared brick atlas (no per-source binding exists to consolidate after the
  Palace review; deferred), native u16 on `/chunks`, warp decode in the worker.

### 2026-11-26, later: progressive refinement frames

- **Progress images during settled refinement** (`1e4dbcc`, `ffee35e`). The server used to send
  nothing between the first preview and the final frame. It now presents the partial refinement
  (one bounded settled pass, lossless) when at least max(400 ms, 5 × last present cost) passed
  since the last image, and the client shows refining frames of the newest request. Lavapipe
  under host load 22–30, 23-source view, orbit release → final: old build none within 60 s
  (2 runs), new build 48.5 / 55.2 s with images arriving throughout. On 9876: release → final
  2.1 s, first final 0.54 s after ready.
- **Native u16 on `/chunks`: not done.** Chunk responses go through the zstd/gzip compression
  layer, which removes the widened high bytes; with uniform records and occupancy the payload is
  already a few MB, so packing would save little wire and no client memory.
- **Warp decode in a worker: not done.** Identity B-spline fields no longer take the warp path,
  so only genuinely deformed instances pay for it; the worker plumbing is not cheap.
- Deployed newvolim `ffee35e` + palace-dev `0ae50f4` on 9876.

### 2026-11-26: context picking by tissue

- Right-click listed every instance in 3D and 2D: the whole-organ instances share large,
  mostly empty canvases, so placed-bounds picking matched all of them. `e83bffe` lists a channel
  only where it holds displayed tissue (a sample above its window start): 3D marches the ray
  through each placed box at a level of about 256 voxels on the longest axis; 2D asks the
  server with the plane point (`planeWorldXyz`) and samples a level of at most 1024 voxels.
  On v3.3 (`sv_a01d…`): 2D clicks on tissue give the one (or two overlapping) instance(s),
  background gives none; a 3D ray through the organ's centre lists 14 of 23 instead of all 23,
  and rays beside the organ list none. B-spline displacement is ignored by the probe.

### 2026-11-26: lean image-layer cards

- Composite order and removal moved from card buttons into the card's "…" menu ("Draw earlier
  (below)", "Draw later (on top)", "Remove from view"), next to a new per-image "Exclude from
  picking" option. Excluded instance IDs are sent with each context-pick request
  (`excludedInstances`) and persisted per instance in saved views (`pickExcluded`).
- "Source labels and objects" appears only when the image's dataset has labels or object tables.
  The client asks once per view (`POST /v1/features/presence` with all new dataset locators); the
  server lists `labels/` and `tables/` (plus authored labels) without reading table rows, and
  uses cached discovery when it already has it.
- "Import candidate pose" was removed from the Placement section. It read a JSON file with
  `referenceDatasetId/referenceRevision/movingDatasetId/movingRevision/physicalUnit/placement`
  and a required `zStatus` ("unverified" / "verified"). It came in with the first multi-image
  comparison change (`c39afe3`, 2026-10-24), has no producer in this repository, and its format
  (a reference/moving pair with an axial z status) is an external slab-stitching workflow's pose
  candidate, not a general ROZT format. Nothing else used it, so `Candidate` and
  `Session::import_placement` went too. Saved/shared views still carry every instance's placement.
- Placement and deformation editing live in the Deform tab and act on the selected layer
  (card click, the tab's layer picker, or choosing an image channel in the pick menu).

### 2026-11-26: one app-wide undo/redo

- The ribbon bar has one ↶ ↷ group with a history list (tooltips name the next entry, e.g.
  "Undo Place whole organ unit 4"). Ctrl/Cmd+Z, Shift+Ctrl/Cmd+Z and Ctrl+Y use it everywhere
  except Proofread, which keeps its own segment-map history shortcuts.
- `AppHistory` (`services/app_history.rs`, order model `undo_order.rs`) keeps only the order of
  `(feature, label)` entries; each feature keeps its snapshots and is stepped by delegation:
  placement (undo and redo; redo is new), deformation/knots (undo, redo), annotations (undo
  only, as before), SAM prompts and SAM label corrections (undo, redo). A redo replays without
  being recorded as a new edit; the history clears when the workspace dataset changes.
- Removed per-feature controls: Deform tab Undo/Redo, Placement Undo, Annotate ↶, SAM prompt
  ↶ ↷ and label-correction ↶ ↷.
- Still separate (server-side or domain-specific histories): segment-map merge/split undo and
  redo (Proofread, label card "Undo merge"), object review "Undo gate application", the
  deleted-object toast, vessel tracing "Undo Through". Layer order, visibility, removal and
  channel display settings are not undoable.
