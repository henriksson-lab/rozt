# SAM segmentation plan

Status: local implementation complete; real-model and cluster deployment validation pending
Scope: interactive segmentation in ROZT using the native Rust implementation at
`/home/mahogny/github/em/found/sam2-rs`
Primary goal: provide good tools for constructing, refining, previewing, and committing SAM
prompts, including a directly drawn mask.

## Implementation status (2026-10-01)

Available for inspection now:

- shared strict prompt and preview contracts in `newvolim-protocol`;
- XY prompt tools for positive and negative points, box, ordered add/subtract/erase brushes,
  filled foreground polygons, undo/redo, clear, candidate scores, stale-response rejection, and
  temporary preview overlays; erase restores the tri-state mask input to neutral;
- an optional Blockflow SAM feature that owns `sam2-rs`, cached image embeddings, plain Rust
  prompt types, and mask-stroke rasterization;
- a bounded ROZT model worker configured with `--sam-checkpoint`; it runs Hiera Tiny outside
  Axum workers and reuses the encoded plane while its dataset, z plane, level, and recipe match;
- interactive **Accept** for a selected model candidate: ROZT reruns authoritative prompts,
  Blockflow writes a sparse OME-Zarr label pyramid through hidden staging and atomic rename,
  feature discovery refreshes immediately, and the actor is audited;
- explicit **Accept as new**, **Replace selected**, **Add to selected**, and **Subtract from
  selected** operations; existing-result edits require a nonzero ID and Blockflow serializes each
  target through a write lock, clones it into staging, applies every pyramid-level change, and
  swaps it atomically;
- deterministic preview fallback when a server has no checkpoint;
- the durable local job store, job list/detail UI, lifecycle actions, logs, fixed memory profile,
  JSON payloads, optional SQLite login, and user administration CLI described below;
- shared job contracts serialize nested enum fields in camel case as well as top-level structs;
  existing snake-case manifests remain readable through explicit migration aliases, and a focused
  protocol test pins the browser/server spelling for output targets. Job catalog schemas are now
  derived with Schemars from those same strict payload structs, with a focused test pinning camel
  case, so the form contract cannot drift into a second hand-written field map;
- incremental ingestion of Blockflow's append-only progress stream, bounded event and log APIs,
  and a Jobs-pane chunk map that collapses z by the least-complete state; job details now expose a
  bounded durable lifecycle timeline and parsed result metadata, with an action to open a
  successfully published dataset and a bulk action to clear completed records;
- a bounded Local Process backend for the registered dataset-inspection job: the same strict
  payload type is deserialized by server and runner, argv launch uses no shell, memory/progress
  paths are explicit environment values, stdout/stderr are separate, process identity is durable,
  cancellation checks PID reuse, and restart recovery reconciles runner evidence; resolved inputs
  are persisted before admission, so genuinely queued jobs restart while a missing handle after a
  recorded spawn intent is conservatively marked lost, and interrupted cancellations resume
  definition-owned cleanup;
- a backend-neutral `BatchBackend` boundary that owns validation, submission, tagged durable
  handles, polling, cancellation, and reconciliation; the same inspection implementation now runs
  both compiled into ROZT and in the isolated companion process and produces matching manifests,
  progress, results, logs, and lifecycle records;
- a configurable file-oriented SLURM adapter that generates a quoted job script from fixed
  profile settings and an optional administrator preamble, submits with direct `sbatch` arguments,
  persists scheduler/cluster identity, polls `squeue` then `sacct`, cancels with `scancel`, and
  preserves accounting-delay uncertainty rather than declaring premature failure;
- opt-in pause/resume capability in the typed job catalog and Jobs pane. Local external process
  groups use identity-checked stop/continue signals, SLURM uses configured `scontrol`
  suspend/resume, paused state is durable across server reconciliation, and cancellation resumes a
  stopped local group before termination so two-phase cleanup still completes;
- SHA-256 artifact identity for compiled-in and external job implementations; the external runner
  verifies its own digest against the immutable manifest before reading the payload;
- a registered, typed `sam.whole-image` local-process job: it reads bounded overlapping crops,
  runs SAM2 automatic masks through Blockflow, assigns each proposal to one non-overlapping core,
  deterministically merges neighboring-window boxes to stable IDs, streams level-zero patches,
  reports every window through Blockflow progress, and builds/publishes the pyramid out of core;
- a whole-image submission panel for result name, channel, timepoint, sampling density and batch,
  window/overlap, minimum area, and optional half-open z range; the server revalidates the same
  strict payload before persisting or launching it;
- cancellation of queued or running local jobs, with process-identity-safe termination and
  definition-owned cleanup after exit; whole-image SAM labels carry the immutable job ID from
  staging through publication, so cleanup removes only that attempt's partial or published result
  while retaining its manifest, progress, and logs; cancellation now has explicit `cleaning` and
  `cleanupFailed` states, a durable owned-artifact inventory, restart-safe retry, and a Jobs-pane
  list of anything left behind;
- administrator-configured separate output roots (`--job-output-root ID=DIR`) exposed through a
  typed browser catalog; output jobs clone immutable source data into a hidden job-owned staging
  dataset, publish it by same-filesystem rename, refresh dataset discovery automatically, and
  return the published dataset ID. `fail` and `replace` conflict policies are ownership-safe;
  cancellation removes the attempt and restores a replaced dataset before reaching `cancelled`;
- whole-image SAM publishes a native spatial NGFF object table paired by result name with its
  label image; rows are derived from the final non-overlapping label pixels and contain stable ID,
  XYZ centroid and bounding box, pixel/voxel count, physical area/volume, and SAM score; table
  staging and publication carry the same job ownership marker and cancellation cleanup as labels;
- interactive SAM new/add/replace/subtract commits now publish or rebuild the same native object
  table inside Blockflow's label transaction; label and table staging install or roll back
  together, physical measurements use the level-zero NGFF scale, prior object scores are retained,
  and removing an object's last voxel removes its row. Existing pyramids are staged with hard-linked
  chunk data, only chunks intersecting the prior object extent or edit mask are privatized, and the
  table update rescans only IDs whose pixels intersect the edit while preserving unaffected stored
  centroids and scores exactly;
- SAM result arrays and object IDs use `uint64` end to end; legacy `uint32` label results remain
  editable when the requested object ID fits their storage type, and the shared protocol preserves
  IDs above JavaScript's exact integer range without routing them through JavaScript arithmetic;
- native source chunks shared process-wide through Blockflow's byte-bounded `ChunkCache`; ROZT
  renderer reads, SAM crop composition, and future `ZarrEnvironment::with_shared_cache` jobs use
  the same repository, while renderer page allocations lease the same fixed memory budget;
- a focused cache integration test warms four level-zero chunks through the browser XY tile route,
  composes the identical SAM crop, and observes decoded-cache hits with the source-read count
  unchanged at four;
- the fixed local compute profile now records backend, CPU/GPU count and optional kind, wall time,
  scratch allowance, memory ceiling, and admission concurrency; external runners receive and
  verify the immutable profile environment, while whole-image SAM reports its source-cache and
  reserved-workspace split in progress and result provenance. Local jobs now acquire weighted
  memory and GPU permits as well as a process slot; SLURM jobs rely on scheduler admission and no
  longer occupy a local process slot for their remote lifetime;
- embedded and companion-process inspection now receive the same typed `JobContext` carrying the
  immutable manifest, resolved paths, memory ceiling, progress path, and cancellation boundary;
  execution rejects a context whose memory ceiling differs from its persisted profile;
- `rozt-sam-probe` composes a pyramid-aware XY plane through ROZT's data path, loads the Blockflow
  SAM adapter, applies point/box/optional mask prompts, verifies that a repeated decode retains the
  same embedding and result, writes a diagnostic PNG, and reports composition, load, encoding,
  first/repeat decode, and host-residency timings;
- append-only commit provenance stored inside each published label group for both interactive and
  whole-image SAM, so actor/prompt/job/input/profile evidence remains with the scientific result
  after its transient job record is cleared;
- login sessions protected by Argon2id password hashes, hashed opaque session and CSRF tokens,
  HttpOnly/SameSite cookies, SQLite migration, and CSRF checks on every mutating API request.
- interactive SAM previews use the shared versioned `application/vnd.rozt.sam-preview.v1` binary
  contract: typed JSON metadata followed by bounded one-bit masks; the browser reconstructs the
  authoritative raster and traces all exposed edges, preserving holes, disconnected components,
  and concavities that the former compact row hull lost.
- the Jobs page uses a dedicated authenticated WebSocket with a shared typed notification
  contract: lifecycle changes are pushed immediately, active jobs emit bounded one-second
  progress ticks, lagged receivers request an authoritative HTTP resync, and the browser
  reconnects automatically; job list, detail, progress, and log HTTP endpoints remain canonical.
- the whole-image SAM process creates its `LocalSession` from the same Blockflow-backed
  `DatasetPixels` cache handle used throughout ROZT, derives its capacity below the immutable
  compute-profile ceiling, verifies retained bytes against that allocation, and records actual
  hits, misses, source reads/bytes, residency, evictions, refusals, prefetch counters, hit rate,
  and encoded ratio in both terminal progress and result provenance.
- Blockflow now owns a plain-Rust `VideoPredictor` adapter around `sam2-rs` temporal memory:
  callers provide ordered RGB8 z slices and point/box corrections and receive object-keyed binary
  masks; its single-frame propagation entry point retains temporal state while allowing ROZT to
  report progress and honor cancellation between slices. ROZT now exposes bounded, revisioned
  temporary propagation sessions with range/direction, incremental slice availability, binary
  slice previews, point/box and drawn-mask corrections, and cancellation checks between slices. The SAM toolbar
  exposes an inclusive z range, propagation direction, live progress, current-z preview, correction,
  and cancellation while retaining the last preview until its replacement arrives. Accepting the
  propagation publishes one uint64 3D label object and its physically calibrated native table in a
  rollback-safe transaction. As slices arrive, the browser retains every revisioned mask and draws
  a volume-wide depth-stacked preview over the 3D pane; correction replaces slices progressively
  while keeping the prior revision visible until each replacement is ready.
  Temporary sessions are bound to the authenticated identity at every status, slice, correction,
  cancellation, and commit endpoint; knowing another session UUID does not expose its prompts or
  masks.
- drawn mask prompts use bounded, identity-scoped binary sessions of sparse 256×256 tri-state
  bitplanes. The browser rasterizes add/subtract/erase strokes in level-zero coordinates, retains
  immediate local feedback, diffs against its previous tile set, and uploads only changed or
  removed tiles with optimistic revisions. Preview and Accept carry only the session reference;
  closing the prompts or dataset deletes the temporary session.
- `labels.measure` is a registered typed local-process job and Jobs-page form. It measures an
  existing uint32/uint64 label result into the native spatial NGFF table, applies physical voxel
  calibration, stages and atomically publishes the table, records immutable attempt ownership,
  reports Blockflow progress, and participates in cancellation cleanup and retained job history.
- Cellpose and StarDist are optional registered executable jobs with strict shared Rust payloads
  and compact Jobs forms. Server configuration fixes the executable/model/weights paths; manifests
  retain SHA-256 identities for all of them, the runner revalidates those identities before direct
  argv launch, and no shell or browser-supplied command is involved. Their Blockflow executables
  now stream native per-block progress, local cancellation terminates the complete process group,
  and a job-owned target lock plus output markers make cancellation cleanup restart-safe. The
  entries remain absent when their executable/model configuration is incomplete. When launched by
  ROZT, both executables derive a byte-bounded Blockflow source cache and planner working-set
  budget from the immutable maximum-memory profile. They publish observed execution, source-read,
  cache-hit/miss, residency, eviction, and refusal counters through a versioned job-owned metrics
  document; the trusted runner validates its schema and job identity and retains it in result
  provenance.
- whole-image SAM defaults to review before publication. The runner finishes the label pyramid
  and paired table under job-owned hidden names, persists an `awaitingReview` state, and exposes
  **Preview in viewer**, **Publish**, and **Reject**. Preview tiles are resolved exclusively from
  the immutable job record and ownership marker, use the normal XY tiled overlay, and are never
  registered as dataset layers. Publish moves the pair into view together; Reject uses the same
  two-phase cancellation cleanup and removes the staged pair plus review record.
- running and paused whole-image jobs expose the same ownership-checked preview source as soon as
  level-zero staging exists. Job notifications refresh visible tiles, transparent unwritten areas
  fill in as blocks complete, and the viewer caps one refresh at 64 visible tiles so a zoomed-out
  large job cannot monopolize rendering or browser memory. Completion upgrades the source to the
  finished review pyramid.
- the Jobs list and detail now expose input/output identity, queue and run duration, elapsed time,
  ETA, submission/start/finish and last-heartbeat timestamps, selectable Blockflow phases, bounded
  recent Blockflow events, separately tailed stdout/stderr with downloads, dataset open/refresh
  actions, and active/failed counts. Dataset, Jobs, and selected-job views update stable browser
  query URLs so copied links and reload return to the same workspace page.

Still required by this plan:

- run the configured Cellpose and StarDist definitions against real model files and validate the
  SLURM adapter against an actual installation (the registration, backend, script generation,
  scheduler commands, durable handle, cancellation, and reconciliation paths are implemented and
  exercised against a fake scheduler boundary);

Phase 0 probe evidence (2026-10-01, CPU): the release `rozt-sam-probe` composed z=30 from
`single/clustered-pbmcs.ome.zarr/0` at pyramid level 2 into 512×245 RGB, loaded the configured
SAM2.1 Hiera Tiny checkpoint, applied a point plus drawn-mask prompt, and wrote
`/tmp/rozt-sam-probe-clustered-pbmcs.png`. It reused embedding generation 1 for an identical second
decode and returned identical masks. Measured times were 654 ms compose, 130 ms model load,
1770 ms encode, 141 ms first decode, and 140 ms repeat decode; observed host RSS was 692 MB. The
current Blockflow adapter explicitly selects CPU. CUDA remains unsupported until it has its own
measured configuration and device-memory accounting.

Whole-image runner evidence (2026-10-01): a bounded one-plane `sam.whole-image` job completed on
`newvol-test-two-channel-gradient`, produced a paired uint64 label and native object table with one
object, and retained source-cache reads and memory provenance in its result. The temporary probe
result was removed afterward. The focused local backend test independently verifies process-group
pause, resume, and cancellation while stopped.

Review evidence (2026-10-01): job `658a703b-3219-479e-9d4c-9e39a6f9da89` reached
`awaitingReview` on the bounded gradient fixture. Its protected preview reported the expected
16×16×8 label geometry and served a valid 16×16 RGBA tile. Reject moved through owned cleanup to
`cancelled`; all eleven declared scratch, review, label, and table artifacts were recorded as
removed and none remained.

Progressive-preview evidence (2026-10-01): bounded job
`d23cff67-7769-4dff-9377-92b87f799b42` exposed only its level-zero 16×16×8 geometry while its
state was still `running`, served a valid RGBA label tile, then accepted cancellation. Backend
termination was followed by ownership-checked cleanup of all eleven declared artifacts, with no
remaining output.

SLURM-boundary evidence (2026-10-01): the focused fake-scheduler release test submits a manifest,
pins CPU, memory, wall-time, GPU-kind, and partition arguments, retains the scheduler and cluster
identity, observes the queued/running path, issues suspend, resume, and cancel through the fixed
executables, and reconciles durable terminal evidence. It passes 1/1; an actual cluster remains a
deployment validation because none is configured on this host.

## Decisions

- Run SAM inference in the ROZT server. The browser owns interaction and overlay rendering; it
  does not load the model.
- Integrate `sam2-rs` behind an optional Blockflow SAM adapter. Neither the ROZT server nor UI
  calls Candle or `sam2-rs` directly.
- Deliver reliable segmentation of one 2D plane first. Add z propagation as a separate phase once
  single-plane editing and persistence are solid.
- Keep SAM prompts separate from ordinary ROZT annotations. They may share pointer handling and
  drawing primitives, but a prompt has inference semantics and a short-lived revision history.
- Keep a prediction temporary until the user accepts it. Accepted masks become an existing ROZT
  segmentation result with a label image and object table.
- Store points, boxes, and user-drawn masks in level-zero image coordinates. Convert them to a
  crop and then to SAM model coordinates only on the server.
- Preserve the editable user mask separately from SAM's low-resolution mask logits. The two have
  different meanings and resolutions.
- Use shared Rust request and response types in `newvolim-protocol`, with
  `#[serde(rename_all = "camelCase", deny_unknown_fields)]`. Do not duplicate SAM wire structs in
  the UI and server.
- Initially make prediction explicit with a **Preview** action. Once latency is measured, point and
  box edits may trigger a short debounced preview without changing the protocol.
- Use SAM2 Hiera Tiny as the interactive default. Model choice remains a server configuration and
  is recorded in result provenance.
- Use Blockflow for whole-image execution, progress, chunk caching, staging, label pyramids, and
  object-table production. Do not build a second large-image scheduler in ROZT.

## Existing pieces to reuse

ROZT already has several parts needed for this work:

- The XY view converts pointer positions into level-zero voxel coordinates.
- Rectangle, polygon, and freehand region tools provide established pointer and draft behavior.
- Label overlays support exact integer IDs, opacity, outlines, selection, inspection, and filtered
  display.
- A `SegmentationResult` associates `labels/*`, `tables/*`, review state, and stable object IDs.
- Segmentation trash, restore, toggle state, gating, and object overlays should work for accepted
  SAM results without a second implementation.
- The split-pane system can host a compact SAM controls pane while the XY image remains large.

`sam2-rs` already provides the model operations needed by this plan:

- `Sam2ImagePredictor::set_image` caches an RGB8 image embedding.
- `ImagePromptBatch` accepts positive and negative points, boxes, and dense float mask input.
- `predict_cached` performs repeated prompt decoding against the cached image.
- `Sam2InteractiveVideoPredictor` supports points, masks, multiple objects, corrections, and
  forward or reverse propagation. A z stack can later be treated as an ordered frame sequence.

One packaging issue must be resolved before integration: the current `sam2-rs` manifest refers to
an absolute local Candle checkout. Blockflow needs pinned, reproducible dependencies, either
through a published version, pinned Git revisions, or workspace vendoring.

## Blockflow investigation and ownership boundary

Blockflow is already the appropriate non-GUI layer for this work. It currently provides:

- out-of-core OME-Zarr attachment through `AttachedImage` and `ZarrEnvironment`;
- halo-aware block decomposition, a task DAG, resource constraints, shared chunk caching, and
  prefetch;
- CPU/GPU model adapters for Cellpose and StarDist;
- a `FragmentOp` path for instance candidates and per-object measurements;
- progress events for local and distributed execution;
- `uint64` label materialization, nearest-neighbor label pyramids, and label registry refresh;
- bounded finalization into the native spatial NGFF object table that ROZT already reads.

ROZT already depends on Blockflow's `ngff-object-table` crate. Adding another ROZT-specific
whole-image engine or label writer would duplicate machinery that exists in Blockflow and would
make results from interactive and batch segmentation diverge.

The ownership boundary is:

| Component | Owns |
| --- | --- |
| `newvolim-ui` | Toolbar, pointer gestures, prompt overlay canvas, local brush rasterization, pane state, preview display |
| `newvolim-protocol` | Exact browser/server commands, responses, revisions, progress messages, binary-mask headers |
| `newvolim-server` | Dataset authorization, HTTP/socket endpoints, private prompt-session lifetime, mapping authenticated datasets to Blockflow inputs, starting jobs, exposing progress |
| Blockflow core | OME-Zarr access, block planning, task execution, cache/prefetch, progress, staging, label pyramids, object-table finalization, publication primitives |
| Blockflow SAM feature | Microscopy-to-RGB composition, coordinate transforms, `sam2-rs` model adapter, cached interactive prediction, automatic-mask candidate generation, whole-image merging |
| `sam2-rs` | Model loading, image embeddings, prompt encoding, mask decoding, automatic mask generation, video/z propagation |

Blockflow's existing `gui` feature is a progress visualizer for Blockflow runs. It should remain
separate from ROZT's scientific viewer UI. Moving non-GUI segmentation code into Blockflow does not
mean moving ROZT controls or canvases into Blockflow's GUI module.

### Why a plain `SegmentBackend` wrapper is insufficient

Blockflow's current `SegmentBackend` takes one scalar `f32` tile and returns local labels. That is a
good fit for existing Cellpose and StarDist adapters. SAM introduces two additional requirements:

1. its microscopy input may be an RGB composition of several source channels;
2. automatic masks from two independently chosen crops can differ and overlap, so the result can
   depend on the scheduler's block cut.

Blockflow's anchored Cellpose implementation already documents the underlying issue: a model with
global attention or positional encoding is not automatically a blockable operator. Whole-image SAM
must place inference windows on a fixed grid in absolute level-zero coordinates. Scheduler blocks
may group those windows for IO and execution, but may not determine where the windows are.

Automatic segmentation therefore needs a dedicated Blockflow workflow:

```text
OME-Zarr channels
  -> fixed normalization and RGB composition
  -> globally anchored SAM inference windows
  -> scored mask candidates with global coordinates and compact RLE
  -> spatially partitioned deterministic overlap/NMS resolution
  -> stable uint64 label materialization
  -> nearest-neighbor label pyramid + spatial object table
  -> atomic publication
```

Candidate ordering must use a total tie break such as score, area, absolute inference-window origin,
prompt-grid index, then mask hash. Cross-window overlap resolution must give the same answer for
different Blockflow block sizes and worker counts. Running `Sam2AutomaticMaskGenerator` once per
scheduler block and accepting each block's labels directly is explicitly disallowed.

The model invocation must also use a fixed inference batch shape or demonstrate that batch
composition does not change accepted masks. Blockflow's anchored Cellpose work found small model
output changes when the same window moved between batch shapes. Whole-image SAM must test this
rather than assume it is absent.

### Blockflow code to add

Add an optional `sam2` feature to the Blockflow workspace. Keep the dependency optional because
SAM and its Candle backends are large and unrelated Blockflow users should not compile them.

The Blockflow SAM module should expose GUI-neutral types and operations:

- `Sam2Device`, `Sam2ModelConfig`, and a pinned checkpoint identity;
- `SamInputRecipe` with one to three channel sources, fixed intensity windows, colors, and a
  preprocessing version;
- `compose_rgb8`, usable both for an interactive crop and an automatic inference window;
- exact level-zero/crop/model coordinate transforms;
- `InteractiveSam2`, which caches embeddings and accepts typed point, box, and dense-mask prompts;
- `SamAutomaticWorkflow`, which generates globally located candidates and performs spatial merge;
- candidate and prediction masks represented as bounds plus RLE, independent of HTTP;
- timing counters for read, composition, transfer, encoder, decoder, postprocess, and merge.

The long-lived `InteractiveSam2` object is instantiated and scheduled by the ROZT server, but its
cache keys and inference behavior are Blockflow code. This keeps HTTP and user identity out of
Blockflow while allowing another application or a command-line workflow to use the same engine.

### Existing Blockflow code to promote or generalize

The Cellpose and StarDist OME-Zarr examples currently contain some production behavior that a SAM
integration would otherwise copy. Before adding the SAM command, move these pieces into reusable
Blockflow library APIs:

- planning a model-segmentation fragment grid from measured cost and resource constraints;
- staging and atomically installing a paired label layer and object table;
- destination conflict policy and resumable work-directory handling;
- segmentation-result metadata and OME label metadata publication;
- general object-table finalization with configurable measured channels and column names.

`build_nearest_label_pyramid`, `refresh_label_registry`, `OmeVolumePyramid`,
`write_label_metadata`, and native object-table writing already live in the library and stay there.
The duplicated `source_levels`, `replace_with`, and example-specific publication sequences should
be replaced by the promoted APIs. Cellpose, StarDist, and SAM then exercise one publication path.

Extract the label/row ownership portion of `InstanceSegment` into a reusable collector that accepts
local labels and measured source views. Existing `InstanceSegment` continues to use it. SAM's final
candidate materializer can reuse it after global overlap resolution without forcing RGB data into
the scalar `SegmentBackend` trait.

ROZT should remove the proposed standalone transactional label writer. Interactive commit calls a
Blockflow label-edit/publication API that patches affected level-zero chunks, updates affected
pyramid chunks and object rows, and advances one segmentation revision. The API must work without
Axum and must be usable by other interactive clients.

### Code that stays in ROZT

The following remains application code:

- SAM panel layout, icons, keyboard shortcuts, and prompt-mode selection;
- canvas drawing, pointer capture, brush interpolation, and local undo/redo;
- shared browser/server wire contracts in `newvolim-protocol`;
- authenticated session IDs, idle expiry, HTTP status mapping, and per-user visibility;
- choosing which ROZT pane and dataset the prompt session follows;
- translating Blockflow progress events into the existing ROZT status UI;
- invalidating viewer caches and selecting a newly committed result.

This boundary also prevents Blockflow from depending on Leptos, Axum, browser concepts, or ROZT's
fixed pane layouts.

## Shared pixel cache between ROZT and Blockflow

The viewer will often have read much of the prompt crop before the user starts segmentation. That
work should be reused, with one important distinction between browser and server memory.

ROZT currently has:

- browser image elements containing rendered 512-pixel composited tiles;
- a server-side `LocalSession::SessionChunkCache` containing decoded source chunks, shared by all
  clones of one dataset session;
- a separate server-side packed-page cache containing renderer-specific `u32` GPU page layouts.

Only the decoded source chunks are suitable as shared SAM input. Browser tiles may come from a
coarser pyramid and have already applied channel colors, black/white windows, clipping, and image
encoding. Sending them back would lose source information and add a network round trip. Packed GPU
pages are also a renderer layout rather than a general image source.

Blockflow's `ChunkCache` is the better common source cache. It retains native decoded bytes by
array and storage-chunk coordinate, has decoded and compressed tiers, coalesces concurrent misses,
accounts bytes, supports pass-through scans, and uses a `MemoryBudget`. ROZT's current cache keeps
all scalar values as `u32` words and has a fixed 512 MiB allowance for every opened dataset. Keeping
both caches would duplicate warmed pixels and could multiply memory use across datasets.

### Required Blockflow cache extension

The current Blockflow cache cannot yet be shared directly. A `ZarrEnvironment` constructs its own
cache, and registering the same array twice creates two unrelated `ArrayId` values. Add a
process-level shared array repository around `ChunkCache` with:

```text
ArrayIdentity
  canonical store/dataset identity
  array path and pyramid level
  metadata fingerprint or dataset revision
  fixed non-spatial indices such as t and c
  dtype, shape and storage chunk shape

SharedArrayRepository
  get_or_register(ArrayIdentity, ChunkFetcher) -> SharedArray
  read_chunks / read_region
  invalidate(ArrayIdentity or region)
  shared MemoryBudget and byte-accounted statistics
```

Two consumers naming the same identity must receive the same cache entry space and coalesce a
simultaneous miss. A window or crop is a read region, not a new array identity. If an underlying
storage chunk contains several timepoints or channels, the first implementation may register a
fixed `t,c` logical view; sharing the physical decoded chunk across views is a later optimization.

Add `ZarrEnvironment::attach_with_repository` or an equivalent constructor so Blockflow jobs use
an existing repository instead of allocating a private cache. The repository remains independent
of any particular execution plan.

### ROZT integration

The ROZT server should own one `DatasetPixels` handle per canonical dataset. It contains the shared
Blockflow repository registrations for the dataset's pyramid arrays. All users viewing the same
allowed dataset share source pixels, while their prompt sessions and predictions remain private.

Migrate `LocalSession::layer_chunk_words_cached` to read native chunks through `DatasetPixels` and
convert them to portable `u32` words only when renderer pages are built. Then remove
`SessionChunkCache`. Retain the packed-page cache because it avoids repeated renderer packing, but
charge its allocations to the same process memory budget instead of maintaining an unrelated fixed
allowance.

The Blockflow SAM engine reads its crop through `DatasetPixels`:

```text
shared native chunks
  + immutable SamInputRecipe
  -> RGB8 crop
  -> cached SAM embedding
  -> prompt previews
```

If the exact source level, timepoint, and channels are already warm, interactive segmentation does
no source IO or decompression. It still has to compose RGB and run the image encoder the first time.
If the viewer displayed only a coarse level while SAM needs level zero, or if SAM uses a channel
that was hidden, only the missing chunks are read. A cache hit must be defined by source identity,
not merely by overlapping screen pixels.

Whole-image segmentation should use different retention policy from interaction. A sequential
batch scan should use pass-through or encoded retention for chunks unlikely to be revisited, while
the current viewport and prompt crop remain decoded and hot. Otherwise a whole-image job would
evict the data needed to keep navigation responsive. Blockflow already has per-array cache tiers;
the shared repository needs per-read intent or leases so an active interactive crop can receive
higher priority than a background scan.

Writes to a label result do not invalidate immutable source-image chunks. Edits to an image source,
replacement of a dataset, or changed array metadata must advance the source revision and invalidate
the corresponding registrations. Label tile and packed-page invalidation remains separate because
those cache derived output rather than source pixels.

### Cache acceptance criteria

- Warm a level-zero crop through the viewer, start SAM on the same recipe, and observe zero source
  reads and zero source decodes for crop construction.
- Request a finer level than the viewer used and observe reads only for that level.
- Start viewer and SAM reads for the same cold chunk concurrently and observe one underlying fetch.
- Run whole-image segmentation while navigating and verify that the batch scan stays within the
  shared memory budget and does not evict pinned viewport chunks.
- Replace or revise an array and verify that neither viewer nor SAM receives pixels from the old
  cache identity.

## User workflow

### Start a segmentation

1. Enter SAM mode and draw a named rectangular **work area** in the XY view. One work area owns one
   plane, its prompts, its mask edits, its latest preview, and links to accepted results.
2. Choose or revisit a work area from the ribbon. Work areas survive reload and server restart.
3. Choose the source image recipe. The default uses the visible channels and their colors, but the
   exact channels and intensity windows are shown and can be changed.
4. Choose **New object** or select an existing SAM-created object to refine.
5. Add one or more prompts inside the active work area.
6. Press **Preview**. The temporary mask appears immediately when inference completes.
7. Add corrective prompts or edit the mask, then preview again.
8. Press **Accept** to add or update the object in the target segmentation result.

The panel shows distinct progress states: preparing image, encoding image, predicting, ready, and
failed. A newly submitted revision supersedes older work, so a slow old result never replaces a
newer preview.

### Prompt tools

The first release contains these tools:

| Tool | Interaction | SAM input |
| --- | --- | --- |
| Positive point | Click foreground that belongs to the object | point label 1 |
| Negative point | Click background or an unwanted neighboring object | point label 0 |
| Box | Drag a rectangle around the object | box corners |
| Mask brush add | Paint pixels that should belong to the object | dense mask prompt |
| Mask brush subtract | Paint pixels that should be excluded | dense mask prompt |
| Mask erase | Remove user edits and expose prediction below | edits the user mask state |
| Polygon mask | Click a polygon and fill it into the user mask | dense mask prompt |
| Use existing object | Select a committed label as the starting mask | dense mask prompt |

Ellipse and freehand-region fill can follow using the same raster mask operation. They are useful
editing gestures, not new SAM prompt types.

Points remain visible above the preview: positive points use green plus signs and negative points
use red minus signs. The box uses a distinct outline. The drawn mask uses two translucent colors
for forced foreground and forced background so the user can see which pixels were explicitly
painted. The predicted mask uses the prospective object color and never hides the prompts.

### Refinement and history

- **Undo** and **Redo** operate on prompt edits, brush strokes, and the latest accepted action.
- **Clear prompts** removes points and boxes while retaining the current preview as a possible mask
  prompt.
- **Clear object** removes prompts and the temporary prediction.
- **Accept as new** allocates a new label ID.
- **Replace selected** updates a selected SAM object.
- **Add to selected** and **Subtract from selected** perform explicit Boolean edits. They should not
  be overloaded onto Accept because destructive behavior must be visible.
- Escape cancels the active gesture. It does not discard an existing preview.

The first version supports one box per object and any number of points. Internally the contract can
carry multiple boxes so the format does not need to change later.

## Mask drawing model

The mask editor needs three states at every edited pixel:

1. unspecified;
2. forced foreground;
3. forced background.

A binary canvas cannot represent all three. Store the editing mask as sparse, fixed-size tiles with
two bit planes, one for foreground and one for background. A stroke updates only intersected tiles.
The two planes are mutually exclusive at a pixel. Recommended initial tile size is 256 by 256
level-zero pixels.

The browser retains the active tiles and rasterizes strokes directly into an overlay canvas for
smooth feedback. It sends only dirty tile patches after a stroke, using a binary body containing:

- prompt-session ID and expected revision;
- plane coordinates (`t`, `z` and XY orientation for the first release);
- tile origin and dimensions;
- foreground and background bit planes, compressed with a simple run-length or zstd encoding.

Do not encode mask patches as PNG or JSON number arrays. PNG does not express the tri-state intent
without an extra convention, and JSON is unnecessarily large and slow.

For inference, the server composes the sparse tiles into the chosen inference crop. Foreground is
converted to a strong positive logit, background to a strong negative logit, and unspecified pixels
to zero. The adapter resamples this field to the mask-input dimensions required by `sam2-rs`.
The user mask remains at image resolution; SAM logits remain an internal prediction artifact.

Brush radius is specified in screen pixels for usable interaction and converted to level-zero
pixels at each event. Store the resulting raster, not the changing radius, so zooming cannot alter
an existing stroke. Stroke interpolation must fill gaps between pointer events.

### Durable work-area storage

Work areas are stored beneath the configured ROZT state directory in
`sam-work-areas/<work-area UUID>/`. `manifest.json` is the durable source of truth. It records the
owner, dataset ID, name, timepoint, z plane, half-open level-zero bounds, image recipe, prompts,
revisions, preview identity, published-result links, and the mask-tile inventory. `index.sqlite3`
is a rebuildable listing index and is not the authoritative prompt or mask store.

Each nonempty 256 by 256 tile is a revisioned binary file in the work area's `mask/` directory.
The foreground bit plane is followed by the background bit plane. Manifest replacement is atomic;
only after it succeeds are unreferenced old tile revisions removed. The cached preview is stored as
the normal binary preview response and can be discarded or regenerated. Accepted labels remain in
the dataset's OME-Zarr label output; the work area stores provenance links rather than another copy
of those label pixels.

Work-area and mask revisions are checked independently. Browser edits use the shared Rust protocol
types with `deny_unknown_fields`, and an outdated update is rejected instead of merging ambiguous
mask or prompt state.

## Image preparation and coordinates

SAM consumes interleaved RGB8 while microscopy sources may have many channels and wider integer or
float types. Every prompt session therefore has an immutable `ImageRecipe`:

```text
ImageRecipe
  source dataset and array
  t and z plane
  channel indices
  per-channel black/white window and color
  normalization version
  level-zero crop bounds
  source pyramid level used for inference
  model input transformation
```

The default recipe snapshots the visible XY composition when the SAM session starts. Subsequent
contrast slider movement does not silently change the model input; the user can explicitly refresh
the recipe and embedding.

The server should read source pixels from OME-Zarr and compose RGB8 directly. It must not segment a
rendered browser PNG. Select the finest pyramid level that gives the crop enough source resolution
for the model while avoiding a needlessly huge read. Record all transformations as affine mappings:

```text
level-zero image <-> source-level crop <-> composed RGB image <-> 1024 model input
```

All public prompt coordinates use level-zero voxel coordinates. Physical spacing is used for UI
readouts and later 3D measurements, not as the prompt coordinate system. Clamp and validate every
prompt against the selected plane and crop.

### Crop selection

For a box prompt, expand the box by a configurable context margin. For points or a drawn mask,
choose the bounding rectangle of all prompts plus context. If the requested crop is too large,
split it into overlapping inference tiles and route each prompt only to intersecting tiles.

The first implementation can impose a documented maximum interactive crop while tiled inference is
built. It must report that condition in the UI rather than silently downsampling an entire large
plane until cells disappear.

## Shared protocol

Add SAM types to `newvolim-protocol`. IDs use opaque UUID strings on the wire and monotonically
increasing revisions within a session.

```text
SamSessionCreate
  dataset_id
  plane { orientation, t, z }
  image_recipe
  target_segmentation
  optional selected_object_id

SamSession
  id
  revision
  state
  model
  crop
  embedding_key

SamPromptSet
  revision
  points[] { x, y, polarity }
  boxes[] { x0, y0, x1, y1 }
  mask_revision

SamPreviewRequest
  session_id
  expected_revision
  prompts
  multimask

SamPreview
  session_id
  revision
  prediction_id
  candidates[] { score, bounds, encoded_mask }
  selected_candidate

SamCommitRequest
  session_id
  expected_revision
  prediction_id
  operation
  target_object_id
```

Use tagged enums for polarity, orientation, session state, and commit operation. Avoid Boolean
fields whose meaning changes by endpoint. The browser imports these Rust types directly; it does
not maintain matching structs in `newvolim-ui/src/api.rs`.

Suggested HTTP surface:

```text
GET    /v1/datasets/{dataset}/sam/work-areas
POST   /v1/datasets/{dataset}/sam/work-areas
GET    /v1/datasets/{dataset}/sam/work-areas/{id}
PATCH  /v1/datasets/{dataset}/sam/work-areas/{id}
DELETE /v1/datasets/{dataset}/sam/work-areas/{id}
DELETE /v1/datasets/{dataset}/sam/work-areas/{id}/prompts
GET    /v1/datasets/{dataset}/sam/work-areas/{id}/preview
PATCH  /v1/datasets/{dataset}/sam/mask-sessions/{id}
POST   /v1/datasets/{dataset}/sam/preview
POST   /v1/datasets/{dataset}/sam/accept
```

Preview masks should use a binary run-length encoding with dimensions and crop origin in a small
header. They should not be returned as base64 in JSON. Server-sent events or the existing socket
transport can report progress and preview readiness; ordinary HTTP remains sufficient for commands.

Every mutating request contains `expected_revision`. A mismatch returns HTTP 409 with the current
revision. Every async result carries its input revision. The browser drops results for older
revisions even if cancellation did not stop the model call.

## Server architecture

The Blockflow SAM feature owns conversion from its typed prompt model into `sam2-rs` tensors, image
composition, crop geometry, coordinate transforms, model loading, cached image embeddings,
mask-logit conversion, output mask extraction, whole-image execution, and the later z-propagation
adapter.

The ROZT server owns a thin `SamService` adapter with:

- one bounded inference queue per compute device;
- one loaded model worker per device initially;
- a small session store for prompt state, user mask tiles, and predictions;
- an embedding LRU cache supplied by Blockflow's interactive engine;
- cancellation flags and revision checks;
- explicit limits for sessions, crop area, mask bytes, queue depth, and idle lifetime.

GPU/model state should stay on its worker thread. Axum handlers enqueue typed jobs and await a
result without holding dataset locks. If the queue is full, return a clear busy response and retain
the user's prompts.

Embedding cache keys include:

- canonical dataset identity and source array;
- level, `t`, `z`, crop, and channel recipe;
- normalization implementation version;
- model variant and checkpoint digest;
- `sam2-rs` preprocessing version.

Memory caching is required. A persistent embedding cache is optional after its format and measured
benefit are known. Cached entries need byte accounting rather than a count-only limit.

The server configuration specifies allowed model variants and checkpoint paths. Clients select a
configured model ID and never submit a filesystem path. Startup validates checkpoint availability;
the feature manifest reports whether SAM is available and why it is unavailable.

## Preview, commit, and storage

A preview is an ephemeral binary mask tied to a prompt revision and image recipe. It can be safely
discarded and recomputed. A commit is a dataset mutation and follows these rules:

1. Verify the session revision and prediction ID.
2. Acquire a short lock for the target segmentation result.
3. Allocate a nonzero `u64` label value for a new object, or verify the selected object for replace.
4. Apply the requested Boolean operation to affected label chunks only.
5. Recompute object measurements for affected IDs: label ID, centroid, bounding box, pixel/voxel
   count, physical area or volume, SAM score, source plane, and timestamps.
6. Write changed chunks and table data through a staging area.
7. Publish metadata and the new segmentation revision atomically.
8. Invalidate affected label tiles, object overlays, and review lookup caches.

The target is an OME-Zarr `labels/<name>` `uint64` multiscale label image plus a native ROZT object
table under `tables/<name>`. Attach explicit `segmentation_result` metadata as described in
`docs/design/GATING_TOGGLE_DESIGN.md`; `label_id` is both the label pixel value and stable object identity.
Background remains label zero.

If the target does not exist, create it through Blockflow's segmentation publisher. Interactive
edits go through its transactional label-edit API rather than through ROZT's read and review paths.
Generate coarse label levels with nearest-neighbor reduction after each affected region,
incrementally where practical.

Committed objects immediately participate in label inspection, selection, outlines, toggle state,
gating, object overlays, trash, and restore. Prompt provenance belongs in result metadata or an
associated provenance table:

- model variant and checkpoint digest;
- ROZT and `sam2-rs` versions;
- image recipe and transform;
- prompt types and coordinates;
- source and target revisions;
- prediction score and commit operation.

Draft work areas and their sparse prompt masks are durable server state. Deleting a work area is an
explicit action. Preview caches may be removed at any time because their input revisions are stored.

## Multi-user behavior

Work areas are scoped to the authenticated user and dataset. Two browsers signed in as the same
user see the same work areas; different users do not see each other's temporary points, masks, or
predictions.

Commits use optimistic segmentation revisions. Two users may infer concurrently. If one commits
first and the second commit touches a now-stale target, the second receives a conflict and must
preview or confirm against the current labels. Never silently overwrite a newer commit.

New object IDs are allocated under the commit lock. Later, a reserved range per session could reduce
lock contention, but it is unnecessary for the first implementation.

## 3D and z propagation

After 2D is complete, add a **Propagate through Z** action using
`Sam2InteractiveVideoPredictor`. Treat ordered z slices as frames while preserving their actual
voxel spacing in ROZT metadata and measurements.

The workflow is:

1. Create or correct an object on one slice.
2. Choose a z range and propagation direction.
3. Encode only the needed slices, with visible progress and cancellation.
4. Preview propagated masks as a temporary 3D label layer.
5. Move to a poor slice, add points or a drawn mask correction, and propagate again in either
   direction.
6. Accept the volume as one label ID and compute 3D measurements.

Do not present z propagation as geometrically isotropic. SAM sees an ordered image sequence; large
or irregular z spacing can make propagation unreliable. Show the physical span and let the user
limit the range. Orthogonal XZ/YZ prompting is a later extension because it requires resampling and
a clear rule for reconciling three orientations.

## ROZT batch jobs

Whole-image SAM should run through a general ROZT batch system rather than through a SAM-specific
background-task endpoint. The same system should run the workflows represented by Blockflow's
current examples, shorter local asynchronous tasks, and later SLURM jobs on other machines.

The design separates four concerns:

1. a job definition says what can run and validates its parameters;
2. a backend launches, observes, and cancels it locally or through a scheduler;
3. Blockflow reports computation progress through its portable progress stream;
4. ROZT persists job lifecycle and presents it independently of any open dataset tab.

### Existing Blockflow support to use

`blockflow-progress` already supplies the transport needed for local subprocesses and a future
shared filesystem:

- schema-versioned append-only JSONL (`blockflow.progress`, version 1);
- a `run_started` header containing volume, phases, grids, operations, and task count;
- block and operation events with monotonic sequence numbers;
- periodic heartbeats carrying admitted/done counts, dropped-event counts, and elapsed time;
- a durable `run_finished` record with success, failure, or cancellation;
- a bounded detailed-event budget while summaries and the terminal record continue;
- `Tail`, which incrementally follows a live file and tolerates partial final records, writer
  restarts, NUL holes, and durable corrupt records on a shared filesystem;
- `Fold`, which reconstructs per-phase percentage, ETA, per-tile state, final outcome, and whether
  detailed visualization is complete.

This format is deliberately independent of the main Blockflow crate and is suitable for ROZT's job
monitor. Blockflow's existing live/replay GUI proves the visualization model. ROZT should reuse
`blockflow-progress::{Tail, Fold}` and the projection semantics rather than running or embedding a
second Blockflow HTTP server.

The progress machinery is available but is not currently attached by the Cellpose and StarDist
example binaries. Every executable promoted into the ROZT job catalog must construct
`StreamingLog::from_jobman_env(ProgressMeta::from_plan(...))` and execute with that listener. The
thin example front ends should use a shared helper so missing progress instrumentation cannot vary
by example.

Blockflow's distributed coordinator is a separate layer. It distributes one bound decomposition
among Blockflow workers and already merges worker event streams. A SLURM allocation may eventually
launch that coordinator plus several workers, but ROZT's batch abstraction must also support a
single ordinary program in one allocation. Do not make all scheduled jobs use Blockflow's
distributed mode.

### Jobs page

Add a permanent **Jobs** tab beside the ROZT brand and dataset tabs. It is global rather than tied
to the currently visible dataset. Show an active-job count badge and a failed-job indicator. The
front page may also show a compact active/recent section, but the permanent tab is the authoritative
view.

ROZT currently represents top-level navigation as a dataset plus a `show_browser` Boolean. Replace
that pair with an explicit `WorkspacePage` enum such as `Datasets`, `Jobs`, and `Dataset(name)`.
Keep the existing open-dataset list separately. Job details are routes within the one Jobs page,
not a growing set of job tabs. Give dataset and job pages stable browser URLs so reload and copied
links return to the same page.

The Jobs list shows:

- name and job definition;
- input dataset and output target;
- backend: embedded, local process, or SLURM;
- lifecycle state;
- workload percentage and current phase when available;
- queue time, run time, and ETA;
- submitter (`anonymous` when authentication is disabled);
- submission and last-heartbeat times.

A job detail page contains:

- **Overview:** state, parameters, resources, executable identity, dataset revisions, and output;
- **Progress:** phase selector and Blockflow chunk grid using pending, running, computed, and
  short-circuited states;
- **Timeline:** a bounded page of recent Blockflow events;
- **Logs:** independently tailed stdout and stderr with download links;
- **Provenance:** immutable manifest, artifact digest, ROZT/Blockflow versions, model/checkpoint,
  backend, scheduler ID, and environment information selected for retention;
- **Outputs:** declared artifacts with **Open dataset**, **Refresh dataset**, or download actions;
- **Actions:** cancel, retry as a new job, and resume only when the job definition explicitly
  supports checkpoints, plus **Clear from list** for a terminal job. Cancelling stops the backend
  and then removes every staging artifact, partial result, checkpoint, and published output created
  by that job attempt before the job is reported as `cancelled`; cleanup failures remain visible and
  offer **Retry cleanup**.

For 3D grids, initially show one z block plane with a z selector and an aggregate mode showing the
furthest or least-complete state across z. Never flatten all z blocks into one ambiguous 2D cell.

The chunk view is diagnostic progress, not a preview of output pixels. A later job definition may
also declare a temporary label group that ROZT can render progressively, but progress remains useful
when no partial scientific output is valid.

### Optional login and current permissions

Add optional cookie-based login backed by SQLite. When authentication is enabled on a new database,
bootstrap this account exactly once:

```text
username: guest
password: guest123
```

Store an Argon2id password hash and salt, never the password itself. Display the login page before
the workspace when authentication is required. Authentication-disabled mode assigns a synthetic
`anonymous` identity so job ownership and audit fields retain one shape in both modes.

Server configuration includes an authentication mode (`off` or `required`), SQLite path, session
lifetime, and secure-cookie setting. Use opaque random session tokens in an HttpOnly, SameSite
cookie; store only a hash of each token in SQLite. Mutating requests require the session plus a CSRF
token. Logging out revokes the database session.

Add CLI administration commands rather than accepting passwords in ordinary command arguments:

```text
rozt-server users add <username> [--password-stdin]
rozt-server users set-password <username> [--password-stdin]
rozt-server users disable <username>
rozt-server users list
```

Without `--password-stdin`, read the password from a terminal without echo and ask twice when adding
or changing it. Changing a password or disabling an account revokes that user's existing sessions.
Usernames are case-normalized and unique. The initial schema leaves room for roles without
requiring them now.

For the first deployment, every enabled user may submit jobs, see every job and log, cancel jobs,
retry them, and clear terminal jobs. Preserve the submitter and actor on every mutation so a later
permissions change does not lose audit history. Registration of external executable definitions
remains an administrator/server-configuration action rather than a browser operation.

Suggested SQLite tables are `users`, `sessions`, and `audit_events`. The job directories remain the
durable source of job execution evidence; SQLite may index jobs for fast listing but must be
rebuildable from their manifests and status files.

### Persistent job model

Use an opaque ROZT-generated job UUID. Persist one directory per job under a configured job root:

```text
jobs/<job-id>/
  manifest.json                 immutable accepted request
  lifecycle.jsonl              ROZT launcher/backend events
  status.json                  atomically replaced summary for recovery
  progress/blockflow.jsonl     one-writer Blockflow progress stream
  stdout.log
  stderr.log
  result.json                  atomically installed terminal result and artifacts
  launch/                      generated argv, environment, and later SLURM script
```

The immutable manifest contains:

```text
JobManifest
  schema_version
  job_id, display_name, submitted_at, submitter
  definition_id, definition_version
  executable/container identity and content digest
  input dataset IDs, canonical identities, and metadata revisions
  payload_schema, payload_version, validated JSON payload
  output declarations and conflict policy
  backend and fixed compute-profile ID
  resolved resources { cpus, memory_per_node, gpus, wall_time, scratch }
  progress level
  retry_of
```

Keep launcher lifecycle separate from Blockflow workload progress. A queued SLURM job has scheduler
state but no Blockflow header. A running process may fail before Blockflow starts. Conversely, a
valid `run_finished` record can exist while SLURM accounting still reports completing. One field
cannot represent all three facts.

Recommended lifecycle states are:

```text
accepted -> submitting -> queued -> starting -> running
                                      |          |
                                      v          v
                                    failed    cancelling -> cleaning -> cancelled
                                                              |
                                                              v
                                                        cleanupFailed

running -> succeeded / failed / lost
```

`status.json` is a derived recovery snapshot. `manifest.json`, lifecycle events, scheduler facts,
the Blockflow trailer, and process exit status remain the evidence. On server restart, reconcile
nonterminal jobs from those files and the backend rather than marking every old process failed.

### Cancellation and owned-output cleanup

Cancellation is an end-to-end job operation, not only a request to stop a process. It has two
ordered phases:

1. stop admission or ask the backend to terminate the running work, then wait until that backend
   confirms that no more writes can occur;
2. run the job definition's cleanup routine and reach `cancelled` only after cleanup succeeds.

This is a required capability for every registered job. A job can be cancelled while queued,
paused, running, or awaiting review. Cancelling it must clean up everything created by that
attempt, including review artifacts and output that crossed the publication boundary before the
cancel request won the lifecycle race. A definition cannot be enabled until it declares its owned
artifacts and implements idempotent cleanup for them.

Every definition declares the files and dataset artifacts it can create. At launch, ROZT writes an
attempt-ownership record inside staging and embeds the immutable job ID in any publish receipt.
Cleanup may remove only artifacts whose ownership record matches that job attempt. It removes
temporary crops, checkpoints that are not retained for resume, partial label and table groups,
pyramid work, separate-output staging, and an output published by the same attempt if cancellation
won a race with publication. It must never remove a source, a pre-existing target, or output owned
by another attempt.

Queued cancellation skips execution and cleans any prepared launch/staging files. Embedded jobs
receive a cooperative cancellation token; local processes and SLURM jobs use their backend cancel
operation. A cancel request racing with successful completion has one durable winner: after
`succeeded`, cancellation is rejected and its published result remains; after `cancelling` is
recorded, that attempt cannot become successful and all of its generated output is cleaned.

Cleanup is idempotent and resumes after a ROZT restart. Failures enter `cleanupFailed`, retain the
job record and ownership evidence, show the remaining artifact list and error in the Jobs UI, and
offer **Retry cleanup**. **Clear from list** remains disabled until cleanup succeeds or an
administrator explicitly resolves the owned artifacts. The manifest, logs, progress, lifecycle,
and audit record are retained after ordinary cancellation until the user clears the terminal job.

### Job definitions and arbitrary Rust

A job request must name a registered definition. Do not accept an arbitrary shell command string.
Each definition supplies:

- stable ID and version;
- display metadata and a typed parameter schema for forms;
- compatible input kinds and required axes/channels;
- output declarations;
- a fixed server compute-profile ID;
- supported backends;
- a runner implementation or versioned executable/container artifact;
- whether cancellation, checkpointing, resume, and progressive outputs are supported.

The initial catalog should wrap selected existing Blockflow examples such as Cellpose, StarDist,
measurements, and SAM whole-image segmentation. Move their reusable implementation into library
functions; the example binaries become thin command-line front ends over the same registered job
implementation.

"Arbitrary Rust code" cannot travel as a serialized closure or trait object. Support it through one
of these explicit forms:

1. a job implementation compiled into the ROZT server and registered at startup;
2. a precompiled, allow-listed executable with a recorded digest;
3. later, a versioned container image or site-managed worker bundle visible to compute nodes.

Dynamically compiling submitted source inside the ROZT server is outside the initial design. It
introduces build isolation, dependency retrieval, compiler resource limits, artifact signing, and
arbitrary-code authorization. It can be added later as a separate trusted build service without
changing the job protocol.

### Typed JSON job payloads

Every job definition has one versioned Rust payload type. Use Serde for the wire and manifest
representation rather than maintaining hand-written field maps:

```rust
trait JobDefinition {
    const ID: &'static str;
    const VERSION: u32;
    type Payload: serde::Serialize + serde::de::DeserializeOwned;

    fn validate(payload: &Self::Payload, context: &JobContext) -> Result<(), JobError>;
    fn outputs(payload: &Self::Payload, context: &JobContext) -> Result<Vec<OutputSpec>, JobError>;
}
```

Derive JSON Schema for each payload type, for example with `schemars`, so the same type drives the
submission form, server validation, stored manifest, embedded invocation, and external executable.
Payload structs use `#[serde(rename_all = "camelCase", deny_unknown_fields)]` and include an
explicit schema/version envelope. Validate again inside the runner so a manually invoked or stale
external job cannot bypass its invariants.

Large binary inputs, masks, and images are referenced by dataset-relative identifiers or declared
artifacts. They are not embedded as JSON arrays. The immutable JSON payload contains parameters and
references.

For an external executable, pass one manifest path rather than placing the JSON on the command
line:

```text
rozt-job-binary --job-manifest <job-dir>/manifest.json
```

Also expose `ROZT_JOB_MANIFEST` for binaries whose entry point is fixed. A compiled-in job receives
the same stored JSON value and deserializes it to the same payload type before running. This makes
local process, embedded, and future SLURM execution use identical data.

### Fixed compute profiles and memory budget

For now, users select a job definition and parameters; the server selects its configured compute
profile. Users do not enter arbitrary partition, account, CPU, GPU, memory, or wall-time values.

Each profile declares at least:

```text
ComputeProfile
  id, backend
  cpus_per_node
  maximum_memory_per_node
  gpus_per_node and optional GPU kind
  wall_time
  scratch_bytes
  local_concurrency or later SLURM settings
```

The resolved profile is copied into the immutable job manifest. Propagate
`maximum_memory_per_node` through the typed `JobContext` and as
`ROZT_MAX_MEMORY_PER_NODE_BYTES` for external programs. Blockflow jobs use it as the outer
`MemoryBudget`: source chunk cache, intermediates, model workspace, output buffers, and renderer
sharing must fit beneath it. Cache size is derived after reserving the job definition's model and
working-set estimate; it must not independently assume it owns the whole limit.

A job may choose a smaller internal cache or working set, but may not raise the profile ceiling.
Record the resolved cache and memory divisions in provenance and progress metadata so an out-of-
memory failure can be diagnosed.

### Backend interface

Define a backend-neutral server trait resembling:

```text
BatchBackend
  validate(manifest) -> BackendPlan
  submit(job_dir, manifest, plan) -> BackendHandle
  poll(handle) -> BackendState
  cancel(handle) -> CancelDisposition
  reconcile(job_dir, saved_handle) -> BackendState
```

Implement these backends:

#### Local process

This is the default for compiled example-style jobs and whole-image SAM. Launch an executable with
an argument vector and explicit environment, without a shell. Set:

```text
JOBMAN_PROGRESS_FILE=<job-dir>/progress/blockflow.jsonl
JOBMAN_PROGRESS_LEVEL=blocks
ROZT_JOB_MANIFEST=<job-dir>/manifest.json
ROZT_MAX_MEMORY_PER_NODE_BYTES=<resolved profile value>
```

Capture stdout and stderr separately. Record PID plus a process start identity so a reused PID
cannot be mistaken for the old job after a server restart. Run jobs under a configurable local
concurrency and resource admission limit rather than spawning everything immediately.

#### Embedded local

A registered compiled job may run through a Rust interface in the server process. Feed events
directly to the in-memory job monitor for low latency, but always mirror the same
`blockflow.progress` stream to disk so recovery, replay, and the UI are backend-independent.

Use embedded execution only for trusted jobs with bounded memory and cooperative cancellation. A
panic, blocking foreign library, allocator exhaustion, or GPU failure can affect the viewer server;
therefore the local process backend remains the default even when code could technically be linked
in-process.

#### SLURM

The first SLURM backend can be file-oriented:

1. ROZT creates the complete job directory and immutable manifest.
2. It creates a submission script from an administrator-owned template.
3. The script invokes a preinstalled versioned executable, exports the progress variables, and
   writes stdout/stderr and terminal wrapper state into the job directory.
4. ROZT submits with `sbatch --parsable` and records the cluster and scheduler job ID.
5. The monitor tails Blockflow progress from the shared filesystem and polls `squeue`/`sacct` for
   scheduler state.
6. Cancellation uses `scancel`, then waits for scheduler confirmation and a terminal wrapper state.

The script template, binary paths, partition/account/QOS settings, modules, and resources belong to
the fixed server compute profile. Client parameters remain JSON data and are never interpolated
shell fragments. Jobs compiled into ROZT run embedded or through a companion preinstalled job
binary; a remote SLURM node cannot invoke code that exists only inside the ROZT server process.

SLURM state and Blockflow state are reconciled conservatively. A stale heartbeat is displayed as
stale; it is not alone proof of failure. A disappeared SLURM job is checked through accounting and
the wrapper result before being called lost. Accounting delay must not overwrite a durable
successful Blockflow trailer.

### Progress ingestion and browser transport

The ROZT server owns job-file access. Browsers never receive filesystem paths and never tail shared
files directly.

For every active job, a monitor retains a `blockflow_progress::Tail` offset and `Fold`. It polls
active local/shared files, persists its offset in `status.json`, and emits compact snapshots through
ROZT APIs. Polling should back off for queued, stale, and terminal jobs. A direct embedded event is
fed into the same fold before or alongside its durable write; sequence de-duplication makes the two
paths safe.

Suggested API surface:

```text
GET    /v1/jobs
POST   /v1/jobs
GET    /v1/jobs/{id}
GET    /v1/jobs/{id}/progress
GET    /v1/jobs/{id}/events?since=<seq>&limit=<n>
GET    /v1/jobs/{id}/stdout?offset=<byte>&limit=<bytes>
GET    /v1/jobs/{id}/stderr?offset=<byte>&limit=<bytes>
POST   /v1/jobs/{id}/cancel
POST   /v1/jobs/{id}/retry-cleanup
POST   /v1/jobs/{id}/retry
DELETE /v1/jobs/{id}
GET    /v1/job-definitions
POST   /v1/auth/login
POST   /v1/auth/logout
GET    /v1/auth/session
```

The dedicated job WebSocket carries typed status notifications so the Jobs badge and open detail
page update promptly. The HTTP endpoints remain authoritative after reconnect or a lagged receiver;
timeline and text-log responses are bounded.

For a future distributed Blockflow execution, use one aggregated progress stream produced by the
coordinator. If workers also retain diagnostic streams, list them as secondary logs; do not make
the browser merge worker events into scientific progress.

### Outputs and dataset consistency

Every job declares outputs before launch. Image-processing jobs write to a staging location and use
Blockflow's segmentation publisher or equivalent atomic publisher only after validation. ROZT
rescans the affected dataset after successful publication and makes the output immediately
openable. Failed jobs may leave named resumable staging artifacts according to the definition.
Cancelled jobs remove everything generated by that attempt before they become terminal, using the
ownership and cleanup rules above.

The normal output mode publishes a label, table, image, or annotation group into the input
OME-Zarr. A job form may instead select a separate output dataset or configured output root. Model
this as a tagged `OutputTarget`, not a path-shaped string:

```text
OutputTarget
  InInputDataset { group_name, conflict_policy }
  SeparateDataset { configured_root_id, relative_name, conflict_policy }
```

Resolve both variants against server-configured roots. The browser never submits an unrestricted
filesystem path. Separate output datasets are added to the dataset registry after atomic
publication and can be opened from the job result.

Acquire target-level write leases before execution or before publication, as declared by the job:

- many jobs may read one source dataset concurrently;
- two jobs may write different result groups if the format operations do not share mutable
  metadata, otherwise publication serializes their registry update;
- two jobs may not publish the same target name and revision concurrently;
- replacing an existing result must be an explicit conflict policy in the manifest.

The manifest records input metadata revisions. A job may continue reading immutable pixels while
the viewer is open. If its source revision changes before publication, the definition decides
whether to fail or publish with explicit stale-input provenance; silent rebasing is prohibited.

### Retention and clearing

Retain job records, manifests, progress, stdout/stderr, and result metadata indefinitely until a
user explicitly clears the terminal job from the Jobs page. Do not age them out automatically.

Clearing is allowed only after a job is terminal. It removes the job from the active index and
deletes its job directory, logs, progress, and unneeded staging files. It never deletes a published
scientific output. If resumable staging data exists, show that it will be lost and require an
explicit confirmation. Keep a minimal SQLite audit tombstone containing job ID, definition,
submitter, actor, timestamps, outcome, and published-output references so clearing the UI record
does not erase the fact that a published result was produced.

Offer **Clear**, **Clear selected**, and **Clear completed**. With the current shared permission
model, every enabled user can invoke them; actor identity is recorded.

### Batch implementation stages

#### Batch stage 1: persistent local jobs

- Add optional SQLite login, bootstrap `guest`, CLI user administration, and the shared initial
  permission policy.
- Add the job store, typed JSON manifest/payload contracts, fixed compute profiles,
  job-definition catalog, and Local Process backend.
- Wrap two existing Blockflow examples as registered definitions.
- Tail and fold `blockflow.progress` and expose bounded APIs.
- Add the global Jobs tab, list, details, chunk grid, timeline, logs, cancel, retry, and output links.
- Make cancellation two-phase: confirm backend termination, then run idempotent definition-owned
  cleanup; expose cleanup progress/failure, remaining artifacts, and **Retry cleanup**.
- Add terminal-job clearing with published-output preservation and audit tombstones.
- Reconcile running and terminal local jobs after a ROZT restart.

Exit condition: a long local Blockflow job survives closing the dataset tab and reconnecting the
browser; its chunk grid updates live; success publishes and opens the output; failure retains useful
logs.

#### Batch stage 2: embedded jobs and whole-image SAM

- Add the Embedded Local backend with the same durable stream.
- Route suitable short asynchronous operations through registered definitions.
- Submit whole-image SAM through the job system and Blockflow workflow rather than a dedicated
  server task.
- Apply local concurrency, GPU ownership, memory admission, and shared pixel-cache policy.

Exit condition: local process and embedded executions produce indistinguishable job records and UI
behavior, and whole-image SAM does not block rendering requests.

#### Batch stage 3: SLURM adapter

- Add configured cluster profiles, script generation, submission, poll, cancel, and restart
  reconciliation.
- Verify progress tailing on the actual shared filesystem, including partial writes and scheduler
  accounting delay.
- Add artifact/container identity and node-side availability checks before submission.

Exit condition: ROZT can submit and cancel one single-node Blockflow job, show queued and running
states separately, follow its chunk grid, and discover its atomically published output.

#### Batch stage 4: multi-node Blockflow jobs

- Package a workflow-specific `WorkflowFactory` into a versioned worker artifact.
- Launch Blockflow coordinator and workers inside one scheduler allocation or coordinated jobs.
- Persist the coordinator's merged event stream as the primary progress file.
- Reconcile worker failure, coordinator outcome, and scheduler outcome in the ROZT job record.

Exit condition: the same registered definition can select local single-process or SLURM
multi-worker execution without changing its scientific parameters or output format.

### Batch acceptance criteria

- With authentication required, a new database creates the `guest` account, login with the
  configured bootstrap password succeeds, plaintext passwords and session tokens are absent from
  SQLite, logout revokes the session, and changing a password revokes prior sessions.
- With authentication disabled, requests receive the synthetic `anonymous` identity and use the
  same authorization and audit paths as authenticated requests.
- Every enabled user can list, inspect, submit, cancel, retry, and clear jobs, and each mutation
  records both submitter and actor where applicable.
- One accepted payload round-trips through the manifest and deserializes to the same Rust type for
  embedded and external execution. Unknown fields, wrong payload versions, and values that fail
  definition validation are rejected before launch.
- The resolved fixed compute profile is immutable in the manifest. Its maximum memory reaches the
  typed embedded `JobContext` and the external-process environment, and derived cache plus reserved
  workspace never exceeds that ceiling.
- A server restart reconstructs queued, running, succeeded, failed, cancelled, and stale jobs from
  durable evidence.
- The Jobs tab remains usable with no dataset open and while switching among dataset tabs.
- A truncated detailed-event stream still shows accurate heartbeat progress and marks chunk detail
  incomplete.
- A partial JSONL append is never shown as a failed job and is consumed after completion.
- Cancellation never reports success until the backend confirms termination.
- Every job can be cancelled while queued, paused, running, or awaiting review. After the backend
  confirms termination, the definition removes all unpublished staging files, review artifacts,
  partial label/table groups, temporary pyramid work, checkpoints, and other outputs created by
  that attempt. If cancellation wins a race with publication, it also removes that attempt's
  published output using its ownership receipt. Cancellation retains the manifest, progress, and
  logs for diagnosis, and never removes a pre-existing result or an output owned by another
  attempt.
- Cleanup is idempotent and restart-safe. A job remains in `cleaning` or `cleanupFailed` with a
  visible artifact list until cleanup succeeds, and only then reaches `cancelled`.
- Retrying creates a new immutable job linked to the old one.
- Output groups become visible only after atomic publication and validation.
- The default output publishes into the input Zarr. A separate output resolves only through a
  configured output root and becomes discoverable after publication.
- Clearing a terminal job removes its logs and working record, retains the audit tombstone, and
  leaves every published scientific output intact. Nonterminal jobs cannot be cleared.
- Local process and embedded jobs produce the same progress projection from the same event sequence.
- A future SLURM backend can be added without changing browser job contracts or job definitions.

### Resolved deployment decisions

- Every enabled user may submit jobs. For now, jobs, progress, and logs are visible to everyone;
  every enabled user may cancel, retry, and clear them, with submitter and actor recorded.
- Authentication is optional and SQLite-backed. A new authenticated deployment bootstraps
  `guest` / `guest123`; CLI commands add users and change passwords.
- Assume the ROZT host and future SLURM nodes see datasets and job directories at the same shared
  POSIX paths.
- Job code is either compiled into ROZT or installed as a precompiled, allow-listed executable.
  Versioned typed JSON payloads cross the process boundary.
- Output normally publishes into the input OME-Zarr, with a selectable separate configured output
  root.
- Compute resources come from fixed server profiles. The maximum memory per node is passed into
  jobs and controls Blockflow's total memory and cache budgets.
- Every queued, paused, running, or review-pending job is cancellable. Cancellation reaches a
  terminal `cancelled` state only after its backend has stopped and idempotent, ownership-checked
  cleanup has removed every staging file, review artifact, partial result, checkpoint, and
  published output created by that job attempt. Cleanup failure remains visible and retryable
  instead of being reported as successful cancellation.
- Retain job data until a user clears the terminal job. Clearing never removes published outputs.

Future decisions remain around the exact SQLite location/session lifetime, concrete local and
SLURM profile values, configured output roots, and whether later deployments need project-scoped
permissions or containers. None changes the initial job contracts.

## Implementation phases

### Phase 0: dependency and executable probe

- Make `sam2-rs` and its Candle dependency reproducible from the Blockflow workspace.
- Add Blockflow's stable shared-array repository and allow `ZarrEnvironment` to accept it.
- Migrate ROZT source chunk reads to that repository, remove `SessionChunkCache`, and retain the
  renderer page cache under the shared process memory budget.
- Add Blockflow's optional SAM feature and a small command-line probe that loads the configured
  checkpoint, composes one OME-Zarr plane, applies point/box/mask prompts, and writes a diagnostic
  mask.
- Promote the common label/table staging and publication code currently repeated by Blockflow's
  Cellpose and StarDist examples.
- Record model load time, image encoding time, prompt decoding time, device memory, and host memory.
- Decide supported CPU and CUDA configurations from measured behavior.

Exit condition: the probe produces a correctly aligned mask from a real ROZT dataset and can repeat
prompt decoding without re-encoding the image.

### Phase 1: prompt editor without model coupling

- Add SAM mode and the compact prompt toolbar to the XY pane.
- Implement positive/negative points, box, mask brush add/subtract/erase, and polygon fill.
- Implement sparse tri-state mask tiles, smooth local canvas feedback, undo/redo, prompt list, and
  clear actions.
- Add shared protocol types and a deterministic fake predictor for end-to-end UI work.

Exit condition: all prompt types remain aligned through pan, zoom, pyramid-level changes, and pane
layout changes; dirty mask traffic is proportional to edited tiles.

### Phase 2: interactive 2D inference

- Add `SamService`, model worker, bounded queue, session endpoints, progress, and cancellation.
- Read through the viewer's shared `DatasetPixels`, compose the selected microscopy channels into
  RGB8, and cache embeddings.
- Return scored preview candidates and allow candidate selection.
- Reject stale revisions and keep the prior preview visible until the new one arrives.

Exit condition: repeated corrective prompts reuse one embedding, stale predictions never flash on
screen, previews align at every zoom level, and a viewer-warmed source crop performs no repeated
source read or decode.

### Phase 3: durable segmentation results

- Implement Blockflow's transactional label-edit/publication API and incremental pyramid updates.
- Implement new, replace, add, and subtract commit policies.
- Create/update the paired object table and explicit segmentation metadata.
- Connect accepted results to the existing label, object, review, gating, and trash UI.

Exit condition: accepted masks survive reload, inspect with the correct ID, appear in 2D and 3D,
and can be toggled, gated, deleted, and restored.

### Phase 4: required whole-image Blockflow workflow

- Add globally anchored SAM inference windows independent of scheduler block size.
- Emit compact scored mask candidates in global coordinates.
- Add spatially partitioned, deterministic cross-window overlap/NMS resolution.
- Materialize stable `uint64` labels, the label pyramid, measurements, and native object table
  through Blockflow's shared publication path.
- Connect a ROZT **Segment whole image** job action to this workflow and stream Blockflow progress
  into the viewer.
- Add byte-bounded caches and operational metrics, then tune block sizes from measured IO, model,
  merge, and write costs.

Exit condition: large images do not require whole-plane RGB materialization; results are identical
across two admitted Blockflow decompositions and worker counts; seam objects are neither split nor
duplicated; and the published result opens directly in ROZT.

### Phase 5: z propagation

- Adapt z planes to the `sam2-rs` video predictor.
- Add range, direction, progress, temporary volume preview, slice corrections, and cancellation.
- Commit a propagated result as one 3D label object and calculate physical measurements.

Exit condition: corrections on multiple slices produce a stable, aligned volume and cancelling a
long propagation leaves the prior preview intact.

### Phase 6: distributed execution and whole-image preview polish

- Allow the whole-image workflow to use Blockflow workers with model/device capability matching.
- Stream completed spatial regions as a temporary label preview without blocking image navigation.
- Add pause/resume and a review step before publishing potentially large object counts.
- Preserve the same candidate merge and publication result for local and distributed execution.

## Validation with limited test scope

Use focused tests around contracts and coordinate correctness rather than broad repeated suites:

- shared protocol JSON and binary round trips, including rejection of unknown or misspelled fields;
- level-zero -> crop -> model -> level-zero coordinate round trip at non-unit pixel spacing;
- positive/negative point and box tensor construction against a known fixture;
- tri-state brush overlap, erase, tile boundary, and dirty-tile encoding;
- old prediction rejection after a prompt revision changes;
- embedding cache hit for a second prompt and miss after an image-recipe change;
- transactional commit interruption, reload, ID allocation, and affected pyramid chunks;
- one end-to-end real-image case for point, box, drawn-mask refinement, and accepted label alignment.
- whole-image equality across two block decompositions and worker counts, including objects crossing
  inference-window and scheduler-block boundaries.

For z propagation, add one anisotropic stack fixture with a correction on an intermediate slice.
Visual inspection remains useful, but the coordinate and committed-pixel checks must be automated.

## Performance measurements

Instrument these phases separately so model time is not confused with storage or transfer time:

```text
source chunk read
channel composition and normalization
RGB transfer to model device
image encoder
prompt encoder and mask decoder
mask postprocessing
preview encoding and network transfer
browser decode and canvas upload
commit label read/modify/write
pyramid update
object measurement update
```

Report cold first preview and warm corrective preview independently. The warm path should not read
source chunks or rerun the image encoder when its cache key is unchanged. Browser mask updates and
prompt drawing must stay responsive while inference is queued.

## Risks and mitigations

- **Model packaging:** `sam2-rs` currently has absolute Candle paths. Pin or vendor both before ROZT
  depends on them.
- **CPU latency:** cached decoding may be interactive while cold encoding is slow. Show phases,
  cache embeddings, bound the crop, and prefer an available CUDA worker without hiding fallback.
- **Microscopy domain mismatch:** channel composition strongly affects SAM. Make the recipe explicit,
  editable, cached by identity, and stored in provenance.
- **Coordinate drift:** retain level-zero coordinates and one tested transform chain; never derive
  prompts from the currently displayed pyramid tile.
- **Large hand-drawn masks:** sparse bit-plane tiles and dirty patches bound browser memory and
  traffic.
- **Concurrent edits:** revision all sessions and segmentation results; reject conflicts.
- **Partial dataset writes:** use Blockflow staging and publish one paired label/table revision
  atomically.
- **Too many generated objects:** keep automatic mask generation out of the interactive first
  release and reuse ROZT's existing visibility cutoff and gating workflow later.

## Completion criteria

The project is complete when a user can open a microscopy image, create and refine one object with
positive points, negative points, a box, and a drawn mask, receive responsive cached previews, and
commit the result into an ordinary ROZT segmentation. The same integration must also run automatic
SAM across the complete image through Blockflow without whole-image materialization and publish a
decomposition-independent result. Both outputs must remain aligned after pan, zoom, pyramid swaps,
and reload; expose stable IDs and measurements; and work with existing selection, 3D display,
toggle, gate, delete, and restore features.

Z propagation and distributed execution are follow-up milestones. Interactive 2D prompting and
local whole-image segmentation are the core deliverables.
