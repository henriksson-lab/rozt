# Portable renderer handover

The viewer's public name is **ROZT — Rusty OmeZarr Tiles**. The GUI, browser
title and root README use this name; `newvolim-*` crate and protocol identifiers
remain internal names and have deliberately not been renamed.

## Jobs-page UI follow-up

`Models` and `Review queue` are currently miscellaneous buttons in the Jobs toolbar. Their
placement is semantically unclear and visually disconnected from both job creation and job
details; redesign them as explicit destinations within the Jobs page rather than leaving them in
the toolbar.

## 2026-10-31 — correctness-by-design architecture

The implementation status of every item in `docs/audits/ROZT_CORRECTNESS_BY_DESIGN_AUDIT.md` is now recorded in
that document's appendix. The architecture to preserve is:

- **Catalog/publication:** one immutable `LiveCatalogSnapshot` is the read authority. Jobs create a
  durable, idempotent `DatasetPublication`; a separate-output job stays `Publishing` until that
  publication is installed and acknowledged. `DatasetId` is opaque and stable, while
  `DatasetRecord` holds source/logical paths, image/feature locators, kind, publication version, and
  fingerprint. Legacy dataset names are adapters, not cache or job identity.
- **Jobs:** built-ins are enumerated by `BuiltinJobDefinition` and described by the shared registry.
  `JobStateMachine` is the lifecycle authority and also derives UI capabilities. Manifests retain
  all nonzero pinned inputs; the scheduler acquires ordered read/write leases and revalidates pins
  under lease. Cancellation, cleanup, retry policy, output reservations, typed result documents,
  lifecycle events, and revisioned `JobProjectionEvent` updates are server-owned rather than
  inferred by the browser.
- **UI ownership:** `DatasetWorkspace`/`DatasetCommandBus`, `AnalysisStore`, and `PlateStore` accept
  completions only for the current generation and semantic key. `WorkspaceRoute` owns typed browser
  restoration. Main, analysis, and calibrated/multi-image 2-D views share `RawPlaneSurface`; the old
  calibrated DOM renderer is gone.
- **Rendering:** `RenderPlan` and `CompositionPlan` assign each scientific semantic exactly once,
  and `ExecutedComposition` validates consumption. Interactive, movie, thumbnail, and export paths
  share `PreparedScientificScene`. Closed views prune dispatch generations.
- **Discovery/cache/source contracts:** all discovery paths use `NgffNodeClassifier`. Resource
  fetches and presentation pins have RAII guards. Source/chunk requests carry required typed source,
  plane, and coordinate identity rather than consulting mutable session defaults.

All numbered audit findings and P2 hardening items are now closed; the appendix in
`docs/audits/ROZT_CORRECTNESS_BY_DESIGN_AUDIT.md` records the final authorities and focused evidence. In
particular, batch admission is journaled before launch, publication gates success on catalogue
acknowledgement, catalogue readers hold one immutable snapshot, persistence is lock/sync/rename
durable, routes and render backends are concrete contracts, and cache waiters use notification plus
request cancellation. The focused transaction tests include
`failed_batch_reservation_creates_no_children_and_leaves_no_reservations`,
`incomplete_batch_journal_rolls_back_every_predeclared_child`,
`separate_output_cannot_succeed_until_publication_is_acknowledged`, and
`catalog_readers_observe_one_complete_snapshot_generation`. Multi-input admission is pinned by
`multi_input_job_does_not_start_when_any_pinned_version_mismatches`.

The one external coherency assumption remains: writers outside ROZT must publish immutable data or
call invalidation/publication after in-place changes. Explicit opaque plugin/private payloads,
storage/GPU array adapters, and further splitting of `app.rs` are maintained boundaries or cleanup,
not alternate correctness authorities. Do not reintroduce parallel catalog, job-lifecycle, 2-D
rendering, or NGFF-classification authorities.

## 2026-10-30 — ownership, contracts, and cache correctness

The eight-part unification pass in `docs/audits/ROZT_UNIFICATION_AUDIT.md` is implemented. The important
operational invariant is that a displayed frame is accepted only for its current dataset version,
semantic render key, and request generation. Main/Analysis 2-D rendering now shares one plane
surface and resource cache; 3-D server/WebGPU rendering has the same typed lifecycle. Catalog,
jobs, and tab restoration have independent owned stores instead of refresh-countdown coupling.

Dataset versions are monotonic and persisted below the server state directory. ROZT job outputs
bump them and evict sessions before publication; external writers must call
`POST /v1/datasets/{dataset}/invalidate`. Job drafts pin concrete versions. The server refuses a
renderer fallback that would lose a channel, LUT, transform, or overlay. Catalog and job wire
contracts, built-in job definitions, endpoint descriptors, and source-chunk validation are shared
Rust types rather than parallel JSON/string conventions.

## 2026-10-27 — graph-heavy Palace rotation path

All six graph-rendering optimizations in `docs/plans/PALACE_RENDERING_OVERHAUL.md` are implemented. A socket
scene revision prepares annotation bindings and markers once; Palace retains a stable immutable
graph buffer; camera projection/clipping and hybrid direct/16x16-tiled raster run on Vulkan; hidden
volume-refinement passes do not redraw the graph; and binary render protocol v5 reports separate
CPU preparation and GPU project/bin, raster and resolve timings. Tile-index overflow falls back to
an exact scan rather than dropping paths.

With all eight graph alternatives visible on
`ahlgren-human-omezarr-BLAZE_pancreas_disc_align-d2ab78f1`, seven warm unseen 200x140 camera poses
measure 23.05 ms median loopback and 21.01--22.78 ms server render. Prepared-scene lookup is about
0.03 ms, project/bin/direct raster 0.68--0.77 ms, and tiled raster 0.031--0.037 ms. The same sequence
on the tiled-only intermediate renderer was 57.1 ms median. Focused Vulkan, prepared-binding, and
protocol regressions pass. The release server is bound publicly on `0.0.0.0:9876`; browser tabs
holding protocol v3 must hard-refresh once.

## 2026-10-17 — scoped identity graphs and durable tracking edits

`docs/design/IDENTITY_MAPPING_DESIGN.md` is implemented in ROZT and Blockflow. The shared
`ngff-label-map` crate defines typed identity domains, explicit scopes, relation
descriptors, compound `(timepoint, id)` keys, exact relation generations, unique-path
validation and one resolver API. The independent on-disk contract is documented in
`docs/identity-graph-v1.md`; `ngff-identity validate` and `ngff-identity migrate`
validate new metadata and migrate legacy label maps.

ROZT discovers explicit graphs and synthesizes compatible graphs for legacy segment maps
and tracking tables. Tiles, inspection, selection, review state, isolation and selected-mask
3D rendering all resolve through typed identities. Tile requests carry an exact generation
and stale requests fail with 409. Color-by detection, track or lineage uses domain-salted
colors, so equal numeric IDs in unrelated domains no longer imply identity. Timepoint-scoped
review state is keyed by `(t, id)`.

Tracking edits are optimistic, revisioned transactions exposed at
`POST /v1/datasets/{dataset}/tracking/{objects}/edits`. Link, unlink, track assignment and
lineage assignment update an atomic identity-state sidecar and append an audit record. Track
IDs survive edits by strongest overlap; unmatched paths and components receive monotonic new
IDs. Blockflow's plate tracking example publishes this identity graph and state directly.

Focused release checks cover the strict shared camelCase mutation contract, stale generation
handling, time-scoped resolution, track/lineage coloring and 3D selection, durable tracking
edits, and the Blockflow tracking writer.

## 2026-10-15 — EM SAM diagnosis and model choices

The saved six-point prompt on `EM-4johan-TiffImages_aligned` was reproduced against the exact
342×162 level-zero crop. Point/crop coordinates and the rendered model input are correct; its
opaque grayscale input spans 12–180 (1st/99th percentiles 49/164). The native SAM2 translation
also has pinned Python mask-logit parity, so there is no evidence that a coordinate or inference
regression explains the poor boundary. Tiny, Small, and Base+ all produce broad masks on this EM
texture; increasing the generic model size alone does not solve it.

The published microSAM ViT-B EM Organelles checkpoint is installed at
`/home/mahogny/github/em/found/micro-sam-rs/checkpoints/vit_b_em_organelles.pt`. ROZT now derives
specific microSAM display/model names from checkpoint filenames and reports the actual SAM2
variant used in preview provenance. The server is running on `0.0.0.0:9876` with Tiny, Small,
Base+, and microSAM EM in the model selector. Workers remain lazy. On this CPU and crop, microSAM
EM took about 9 seconds for a new embedding and 0.5 seconds per cached prompt decode.

## 2026-10-13 — plate tracking is stored in-place

The Aftab plate's 12 tracking results now live below their field image groups as
`labels/`, `tables/`, and `tracking/`; the old `.tracking` sidecar and the duplicate
A1-only `.lineage-A1` run were removed after validating every result. The Blockflow
plate tracking command no longer exposes a separate output directory and writes into
the input plate by default. Its separate-output path remains internal to regression tests.

Plate details expose a field's `tracking` results whether they are embedded or from a
legacy test overlay. The plate grid's Detections and Tracks displays and the well
inspector use these results. A live A9 check reported 20,108 detections and 3,867
tracks; the live plate response reported embedded tracking for all 12 populated wells.
The release UI and server build successfully. ROZT is running on `0.0.0.0:9876` with
the Teresa root and the native SAM2.1 Hiera Tiny checkpoint.

## 2026-10-12 (later) — trail span: whole tracks and whole movie

The ribbon's Trails group has a **span** selector, so a full track no longer
needs typed back/ahead numbers:

- **recent**: back/ahead around the current timepoint, as before;
- **whole tracks**: the full path of every cell in view now;
- **all tracks, whole movie**: every track with a detection in view at any
  timepoint, drawn in full.

Back and ahead are shown only when the span is recent, and the span only when
"selected only" is off; otherwise they would have no effect. `TrailSettings::window()`
is now the single source of the window for 2D requests, 3D requests and the 2D
fade. Previously selected-only trails were requested over the whole series but
faded as if the window were back/ahead.

Whole-movie mode sends `anyTime=true` on the trails route (and `anyTime` in
`TrailOverlay` for 3D). The server then picks tracks from rows in view at any
time in the window, not only at `t`, with a cap of 10 000 tracks instead of
2 000.

On the A1 lineage run, the counts are:

- whole movie: 2299 tracks, every track in the result, at any timepoint;
- recent and whole tracks: 1600 at t 0 and 1701 at t 9.

**Evidence:**
- The lineage test asserts that the any-time window includes track 1.
- Server bin: 69 pass, the same 11 fixture failures. UI: 18/18. Protocol: 10/10.
  wasm32 check is clean.
- Checked in Playwright: the selector works, and back/ahead and the span
  appear only when they have an effect.

## 2026-10-12 — trails in every slice pane, gaps and lineage events

**Side panes.** Trails are drawn in the XZ and YZ panes as well as XY. Each pane
loads its own trails with its own viewport bounds (the cut axis is the same slab
as its objects), so a pane shows the tracks crossing its slice. `Session.trails`
is now `[PaneTrails; 3]`, indexed by pane, with a generation counter per pane.
`load_trails(pane, bounds)` is called from `load_objects` and
`load_side_objects`.

**Gaps inside a track.** `FeatureStore::tracking_trails` breaks a track's own
path where frames are missing. The missing stretch becomes a separate connector
of kind 3 (gap), so it is dashed like gap links between tracks.

**Divisions and merges.** `TrailsResponse.events` lists each division (kind 1)
at the dividing track's last detection and each merge (kind 2) at the merged
track's first detection. An event is reported once, whichever side of it is
drawn, and only inside the time window.

- **2D:** amber diamonds and magenta squares with a white outline, fading in
  time like the trails.
- **3D:** dots of the same colours (`trail_event_color`), appended to the
  marker set after the overlay markers, so they are not counted in its stats.
- **3D gaps:** dashed by splitting the segment into an odd number of pieces,
  about two voxels each, and drawing every other one. The wire format is
  unchanged.

**Evidence:**
- New test `trails_dash_gaps_inside_a_track_and_mark_merges`. Division
  assertions were added to the lineage and 3D trail tests.
- Feature-store tests: 21/21. Server bin: 69 pass; the same 11 fixture tests
  fail as before. UI tests: 18/18. wasm32 check is clean.
- Checked by querying the trails API:
  - the lineage run `cp-A1-lineage` has gaps, divisions and merges at every
    frame;
  - ROW1 was tracked frame to frame, so it has none.
- Checked in a Playwright screenshot on `synth3d`. Its `make.py` now adds a
  gap in track 4 and a merge of tracks 5 and 6 into 7 at t 8.

## 2026-10-04 (evening) — read-only accounts, operation whitelist, passwordless guest

**Access policy (whitelist).** `crates/newvolim-server/src/access_policy.rs` lists every API
route and method as one named operation (`OPERATIONS`). It is the one place to review what users
are trusted to do. Each operation has:

- an `AccessClass`:
  - `Public`: health and sign-in;
  - `Read`;
  - `View`: display state such as contrast, visibility, render settings and extra layers;
  - `Write`: annotations, review, SAM, segmentations and rescans;
  - `Jobs`: submit, cancel, pause, resume, approve, reject, retry and clear;
- an audit flag. `Write` and `Jobs` are audited, except SAM previews and mask-session edits,
  which are too frequent; a SAM accept or commit is audited.

`auth_gate` is now a `route_layer`, so it can see the `MatchedPath`. It works in this order:

1. It looks the operation up, and refuses with 403 any route not in the policy.
2. It lets `Public` operations through.
3. It requires a session, and a CSRF token for anything other than GET or HEAD.
4. It refuses read-only accounts any `Write` or `Jobs` operation, with 403
   "read-only account: <op> is not permitted".
5. It writes `op:<name>` to `audit_events` before an audited operation runs. If that write
   fails, the request is refused.

With `--auth off` the actor is `anonymous` with full access, and audited operations are still
logged. `GET /v1/auth/policy` returns the whole table, with `allowed` set for the caller.

The test `the_policy_and_the_router_name_the_same_operations` reads `app_router`'s source and
fails if a route has no policy entry or an entry has no route. A new route therefore cannot
ship unclassified. Another test checks that a GET is only ever `Public` or `Read`.

**Read-only accounts.**
- The `users.readonly` column is added on open, so old databases keep working.
- It is read on every request, so changing it applies to existing sessions.
- `AuthSession.readonly` tells the UI. The UI shows a "read-only" badge and disables:
  - the Run SAM, Run Cellpose and Run StarDist buttons;
  - job actions;
  - SAM mode;
  - annotation drawing tools.

  The server enforces all of this regardless of the UI.

**Guest.** `users guest enable [--writable]` creates or updates the `guest` account:

- its password hash is empty, so no password opens it;
- it is enabled, and read-only unless `--writable`.

`users guest disable` disables it and ends its sessions. While it is enabled and
`--auth required` is on, `AuthSession.guestAvailable` makes the login page offer
"Continue as guest" (`POST /v1/auth/guest`). Giving the guest a password with `set-password`
withdraws passwordless access.

**Accounts come only from the account database.**
- The old `guest`/`guest123` account, created for an empty database, is gone, so an empty
  database has no accounts.
- With `--auth required` and no enabled account, the server prints a startup warning naming the
  `users` commands.
- `AuthSession.noAccounts` makes the login page say that no accounts exist and how to add one.
- Accounts that existed before are kept.

**CLI.**
- `users add <name> [--readonly]`
- `users readonly <name> [--off]`
- `users guest enable|disable`
- `users list` shows the `readonly` and `passwordless-guest` flags.

**Tests.** The server bin has 67 passing (5 new) and the same 11 fixture failures. Protocol
8/8 and UI 18/18 pass. Checked live with `--auth required`: guest sign-in, the badge, a 403 on
job submit, and disabled drawing tools.

## 2026-10-04 (later) — ribbon, docked Y slider, 3D trails

**Ribbon.** `app/ribbon.rs` replaces the floating `.toolbar`. It is a strip
above the panes, part of the layout, so it never covers a pane. It has tabs of
labelled groups, with the label under each group as in Office:

- **View**: layout, view mode, 3D renderer, camera.
- **Annotate**: navigate, regions, lines, measure, edit. Choosing a tool here
  turns SAM off.
- **SAM**: mode on/off, prompts, prompt history, preview and accept, propagate
  through z. The SAM markup is the old toolbar's, regrouped. A "SAM on" badge
  shows in the tab row.
- **Tracking**, shown only when a tracking result exists:
  - trails: 2D, 3D (3D datasets only), back/ahead, drift, selected only;
  - track stepping and parent/child jumps;
  - lineage and time-series pane presets.

  The trail settings left the sidebar Tracking card.

The ▴ button collapses the ribbon, and a tab click shows it again. The ribbon
keeps no state in the session.

**Y slider.** `YAxisSlider` is a 30 px column docked beside `.viewer-area`
(`.viewer-row`). It used to be an absolute overlay that covered the right-hand
pane.

**3D trails.**
- `ObjectOverlayRequest.trails: Option<TrailOverlay>` carries back, forward,
  drift, width in pixels, max tracks and the `only` tracks.
- `FeatureStore::object_markers` turns `tracking_trails` into
  `MarkerSet.segments`. These are coloured with the track's `hashed_color` and
  faded by distance in time, as in 2D.
- The marker wire format is now `RZMARK02`, which adds a segment count and
  32-byte segments. `RZMARK01` still decodes.
- `points::splat_marker_set` draws segments, then markers. It is used by
  `composite_scene_overlays` (server frames) and by the browser compositor.
- Segments are depth-tested against the volume's first opacity and clipped at
  the camera plane. Each segment is stamped once per screen pixel, and each
  stamp is projected exactly.
- 3D trails need the detections layer to be visible, because they ride on its
  marker request.

On a synthetic 3D time-lapse, server frames draw them as expected. The WebGPU
path calls the same function but was not seen running: headless Chrome had no
adapter.

**Tests.**
- `newvolim-residency` 10/10, including segment depth, blend and clip, and v1
  decode.
- `newvolim-server` bin 62 passing, with the same 11 fixture failures.
- `newvolim-portable` lib 51 passing, with the same 29 fixture failures.
- protocol 8/8 and UI 18/18.

## 2026-10-04 — time-lapse tracking and lineage views (`docs/plans/LINEAGE_PLAN.md` items 1–11)

Not committed. The plan, with its status and known gaps, is in `docs/plans/LINEAGE_PLAN.md`.

**Time.** `ObjectsQuery.t`, `LabelTileQuery.t` and `ObjectOverlayRequest.t` select a
timepoint. Label tiles and inspection read plane `t` of a `[t,(z,)y,x]` label
array (`LabelLayer.timepoints`). Object tables that declare a time column (the
blockflow `tracking` extension's `time_column`, otherwise a `t` coordinate) are
filtered per frame (`ObjectSummary.timepoints`).

**Overlay datasets.** A zarr group whose attributes contain
`{"overlay":{"version":1,"source":...}}` is listed as an overlay of its source
image (`DatasetListEntry.overlayOf/overlays`). It is not listed as a separate
image. Feature handlers resolve labels and tables through `resolve_features`,
which reads the overlay root and uses the image's transform. `GET /v1/plates`
groups HCS wells for the front-page `PlateGrid`.

**Tracking.** `tracking.rs` reads the detections, tracks and links tables, using
the table extension roles or the legacy `tracking/<name>/tracking-summary.json`.
The tracks and links tables are hidden from the table list. The routes live
under `/v1/datasets/{d}/tracking/{objects}/`:

- `tracks/{track}`;
- `lineage/{track}`;
- `overview` (lineage bubbles);
- `resolve/{id}`;
- `trails`;
- `series`;
- `band`.

Gates gain `Frame{t}` and `Track{column,stat,min,max}` clauses. The stat is
mean, min, max, first, last, delta or length.

Categorical marker colours use the same `hashed_color` as label tiles, so a
track has one colour in both. The colour constants are pinned in
`newvolim-ui` tests.

**UI.** The new code is `app/tracking_view.rs`:

- track selection follows the timepoint;
- keys `[ ]` step a track and `{ }` jump in the lineage;
- the lineage panel and the time-series panel (with a population band) are panes,
  presets `TwoDLineage`/`TwoDSeries`;
- trails appear on the 2-D overlay;
- the object context menu can select, include or exclude a whole track;
- the gate panel has frame/track scope controls.

**Tests.** `newvolim-protocol` 8/8 and `newvolim-ui` 18/18 pass. The
`newvolim-server` bin has 61 passing and 11 failing. The 11 failures predate
this work: they need missing `test-data` fixtures or `dist`. Build the UI with
`trunk build --release`. `app.rs` only type-checks for
`wasm32-unknown-unknown`. `main.rs` was not rustfmt-clean before this work, so
it was left unformatted. The other touched files are formatted.

**Example data.** Blockflow's `examples/plate-timelapse-tracking` wrote the
results under
`/husky/henriksson/tecan-img/ROW1_KIN_30min_Calcium_assay_Aftab_20250226.ome.zarr.tracking/`.
These are frame-LAP results, and the 12 wells are tagged as overlays.

## 2026-10-02 — cell detections at cFos scale, hidden image layers

**3D markers.** Object tables are no longer turned into locked QuPath point annotations (that
path was capped at 3,072 objects by Palace's 4,096-primitive compositor, truncated in grid order,
drew everything at depth 0 and floored Z). `newvolim_residency::points` now owns 3D markers for
both frame paths: `FeatureStore::object_markers` builds a `MarkerSet` (Palace-local physical ZYX =
level-0 voxel × level-0 spacing, full float Z, colour, radius) over the whole dataset extent, and
`splat_markers` projects it with the fitted camera basis (the same formula as
`palace_frame::project_point_with_basis`) and splats sphere-shaded discs into the finished frame
with a z-buffer tested against the frame's first-opacity attachment. Annotations are composited
after the markers against the marker-lowered depth; the frame's returned depth is the volume's,
so picking is unchanged. Server frames do this in `routes::composite_scene_overlays` on every
route (the native recorder still draws annotations itself; the Vulkan last resort has no
markers). The browser fetches the binary set once from `GET /v1/datasets/{d}/objects-3d`
(cached by URL) and splats it after its WebGPU residency pass with the plan's `RayCamera`.
A CPU splat was chosen over a GPU point pass because both frame paths already end with CPU
attachments and the CPU annotation compositor; it measured fast enough (below). Marker sets are
cached per dataset in the feature store, keyed by requests, spacing, budget, the discovered
tables and each table's review revision, so a camera move only pays for the splat.

**Budget and decimation.** Default 250,000 markers (`DEFAULT_3D_OBJECT_BUDGET`, server cap 2 M per
request). Above it, one keep fraction shared by all overlays keeps the objects whose SplitMix64
hash of the object ID (row number without IDs) lies below a threshold. The fraction is quantized
to quarter octaves, so the sample is deterministic, unbiased in space and measurements, stable
while panning, and nested (zooming in only adds objects). The 2D object query uses the same
decimation instead of returning nothing above 100,000 (`ObjectQueryResult.decimated`); the
cards say "showing a N sample of M" and the 3D note says "3D: showing N of M (sampled)". Socket
frames carry `objectsShown`/`objectsTotal`; HTTP frames add an `objects` Server-Timing entry.
Marker size: the layer's Size (pixels), or "3D size by" a voxel-count column (defaulted to a
numeric `size`/`voxels`/`voxel_count`/… column): radius = ∛(3·count·voxel volume / 4π).

**Hide the image.** Image layer cards have a visibility checkbox (`PUT
/v1/datasets/{d}/layers/{layer}/visibility` `{"visible":bool}`, or the socket message
`{"dataset","requestId","layerId","visible"}`, answered like a channel edit). With no visible
image layer, server 3D frames are `portable-empty` (transparent background, overlays on top),
the browser plan has no layers and only the camera, and orthogonal replies keep the geometry
with transparent slices. The 3D storage refusal already considered only visible layers; the UI
now clears it when a layer is hidden, so unrenderable images can be hidden to see the cells.

**2D panes.** XZ and YZ panes query and draw objects within the slab around the crosshair's Y
or X with the same fade as XY (`side_points`).

**Physical coordinates.** CSV/Parquet coordinate columns ending in `_um`/`_µm`/`_micrometer`/
`_micron`, or a native table whose X coordinate column has a length unit, are converted at
discovery to level-0 voxels with the dataset's level-0 scale/translation and axis units. Voxel
tables are unchanged. The CSV binary cache is now `ROZTOBJ3` (stores the unit; old caches are
rebuilt once). ClearMap cell lists use x = column (fastest array axis), y = row, z = plane —
newvolim's x, y, z.

**Test data and measurements** (release, 800×600, this host). Test dataset
`/big/henriksson/temp/claude-tmp/cells-test/tile_05x06.zarr` (metadata copy + symlinked levels
of `osf-sa3x8/tiles/tile_05x06.zarr`) with `tables/clearmap-crop` (34,442 ClearMap cells),
`tables/clearmap-crop-um` (same in µm; converts back within 2e-13 voxels) and
`tables/synthetic-500k`. The cell crop `real_crop_cellmap_stitched.npy` is float64 indexed
[x, y, z] and equals zarr level 0 channel 0 at x+16, y+640, z+1792 exactly (channel 1 does not).
3D server frames: volume alone 50–90 ms; +3 ms with 34 k markers and +30 ms with 250 k markers
(cached set); the first frame after an overlay change adds the build (≈80 ms for the 500 k
table, 3 ms for 34 k). Hidden image: 2 ms empty frame, 7–9 ms with 34 k, 32–40 ms with 250 k.
2D whole-tile query: 55 ms for 34 k points, 150 ms for 500 k (88 k decimated sample, 9.5 MB
JSON); a slab query over the 500 k table 15–40 ms. Headless Chrome 104 (no WebGPU) showed the
cells in XZ/YZ at the crop's position, the hidden-image 2D/3D views, and the sampled-count notes;
the browser WebGPU marker path is compiled and unit-tested but has not been seen in a browser.

## 2026-10-01 — cancellation cleanup and SAM object tables

Separate job outputs are now implemented end to end. `--job-output-root ID=DIR` registers an
administrator-controlled writable root and the Jobs page offers those IDs with a relative Zarr
name and fail/replace policy. ROZT clones source metadata plus immutable chunks into a hidden
job-owned sibling, runs the existing definition there, atomically renames it into place, refreshes
the dataset registry, and records `outputDataset` in the result. Cancellation removes staging or
published output owned by that attempt and restores a replaced dataset. Older cleanup inventories
are upgraded with known job scratch paths. The focused replacement/cancellation test passes.

The embedded inspection implementation and companion runner now construct the same typed
`JobContext`; it carries the immutable manifest, resolved paths, cancellation callback, progress
path, and memory ceiling and rejects a ceiling that differs from the manifest.

Job payload JSON Schema is generated from the same Schemars/Serde Rust structs used by browser,
server, manifest, and runner. A focused protocol test verifies camel-case names and closed object
schemas. Local admission now holds weighted memory and GPU permits in addition to its concurrency
slot; SLURM jobs do not consume those local permits while running remotely.

`rozt-sam-probe` is the standalone integration probe requested by phase 0. It opens an OME-Zarr
through `LocalSession`, composes a pyramid-aware XY plane, selects one channel, invokes
Blockflow's cached SAM predictor with point/box/optional mask prompts twice, verifies embedding and
mask reuse, writes a PNG overlay, and prints load/compose/encode/decode/RSS metrics.
The release probe was run on `single/clustered-pbmcs.ome.zarr/0`, z=30: it produced an aligned
512×245 diagnostic mask, reused embedding generation 1 with identical repeated output, and measured
654 ms compose, 130 ms load, 1770 ms encode, 141/140 ms decode, and 692 MB RSS on CPU. This run
also exposed and fixed missing default-layer preparation in both the probe and whole-image runner.

Batch cancellation is now a two-phase durable lifecycle. A job reaches `cancelled` only after its
backend has stopped and its definition-owned artifact inventory is empty. `cleaning` and
`cleanupFailed` are protocol states; cleanup status lists owned, removed, and remaining artifacts,
the Jobs pane offers **Retry cleanup**, and restart recovery resumes the cleanup. Completion and
cancellation have one lock-ordered winner, and the spawn/handle race is closed: cancellation can no
longer be overwritten by a late `running` or `succeeded` update. A focused live local-process run
went `accepted -> starting -> cancelling -> cleaning -> cancelled`, with no late running event and
no remaining artifacts.

Whole-image SAM defaults to a review boundary. Its completed label pyramid and object table remain
hidden under job-owned staging names while the job is `awaitingReview`. The Jobs pane can open the
staged label as a normal tiled XY overlay without registering it as a dataset feature, then publish
the label/table pair or reject it. Preview routes derive the staging path from durable server state,
verify the job ownership marker, and use `no-store`; no client filesystem path is accepted. A live
bounded job served its 16×16×8 preview and Reject removed all eleven declared artifacts before the
state became `cancelled`.

The preview source is also available while a whole-image job is running or paused. Before final
metadata exists it exposes only level zero, refreshes visible tiles on job notifications, and caps
each browser refresh at 64 tiles; users zoom into a large result to watch completed spatial regions
without competing with ordinary navigation. A live running job served a valid tile and subsequent
cancellation removed all owned output.

The SLURM backend now has one focused fake-scheduler integration test covering resource arguments,
durable scheduler/cluster identity, running reconciliation, suspend, resume, cancel, and terminal
receipt reconciliation. It passes in release mode. No real SLURM installation is configured on
this host, so shared-filesystem and accounting-delay behavior still needs deployment validation.

The shared Blockflow cache has direct viewer-to-SAM integration evidence: a focused release test
warms four level-zero chunks through `portable_xy_tile_png`, composes the same area through
`portable_xy_crop_rgba`, observes decoded-cache hits, and keeps source reads fixed at four.

External jobs now advertise pause support in the typed definition catalog. The Jobs pane exposes
**Pause** and **Resume** for those definitions; local process groups use identity-checked
`SIGSTOP`/`SIGCONT`, while SLURM uses the configured `scontrol suspend`/`resume`. Paused jobs retain
their admitted memory and devices, survive server reconciliation, and can still be cancelled; the
local cancel path resumes a stopped group before sending `SIGTERM` so cleanup cannot hang.
The focused Linux process-group test exercised stop, continue, and cancellation after stop. A live
one-plane whole-image SAM job also completed through the rebuilt runner on
`newvol-test-two-channel-gradient`, published one object with label/table and cache provenance, and
confirmed the missing-layer runner fix; its probe output and registry entry were removed afterward.

Whole-image SAM now stages and publishes a native spatial NGFF object table beside its label result.
Rows are measured from final core pixels after overlap resolution and include stable ID, XYZ
centroid and bounding box, pixel/voxel count, physical area/volume, and SAM score. Labels and tables
carry the immutable job owner marker and both are removed when cancellation wins publication. The
native table writer test passes in release mode.

Interactive SAM commits now use Blockflow's paired label/table transaction as well. New, add,
replace, and subtract operations stage unchanged label chunks with copy-on-write links, privatize
only chunks touched by the old object extent or new mask, and rescan only object IDs intersecting
that edit. Unaffected table centroids and scores are preserved exactly. The transaction applies the
dataset's NGFF voxel scale and installs or rolls back the label and table together. A focused release test publishes a four-pixel
object, verifies its ID/area/score row, subtracts it, and verifies the table has zero rows.

New SAM label arrays and IDs are `uint64` throughout Blockflow, ROZT's server contract, and the UI.
Existing `uint32` results remain editable for IDs that fit. The focused Blockflow transaction test
uses an ID above `u32::MAX`; the protocol test also pins exact JSON round trips above JavaScript's
safe integer range.

SAM previews now use a versioned binary response with typed JSON metadata followed by bit-packed
candidate masks. The decoder strictly bounds dimensions and candidates and rejects truncation,
padding, duplicates, and trailing bytes. The XY pane traces exposed raster edges locally, so holes,
separate components, and concavities match the mask that Accept will publish. The old model-side
row hull is gone; deterministic no-checkpoint previews retain their analytic fallback boundary.
Drawn foreground/background/erase prompts are rasterized in level-zero coordinates into sparse
256×256 tri-state bitplanes. The browser keeps immediate stroke rendering, uploads only changed
tiles through revision-checked binary mask sessions, and sends the small session reference with
Preview or Accept. Sessions are scoped to the authenticated user and dataset and are deleted when
the prompts or dataset close.

The Jobs page no longer polls its job APIs every three seconds. An authenticated job WebSocket
uses the shared `JobNotification` contract, pushes lifecycle changes immediately, emits one-second
ticks while jobs are active, reports subscriber lag as a resync, and reconnects automatically. Each
notification triggers the existing bounded authoritative HTTP reads for lists, detail, and progress.
The same detail pane now reads the bounded Blockflow event and independent stdout/stderr endpoints,
offers log downloads and phase selection, and displays queue/run/elapsed/ETA plus heartbeat times.
The list includes input-to-output identity and the tab reports both active and failed counts.
Dataset, Jobs, and selected-job navigation writes stable query URLs that survive reload and can be
copied without forcing a page load while navigating.

Whole-image SAM retains the `DatasetPixels` cache handle used by its `LocalSession`, checks final
resident bytes against the cache allocation derived from the fixed compute profile, and writes
actual hit/miss, source I/O, residency, eviction, refusal, prefetch, hit-rate, and compression-ratio
counters to the Blockflow terminal progress record and result provenance.

Blockflow's SAM adapter now exposes `VideoPredictor`/`VideoSession` using RGB8 z slices, plain
point/box corrections, object-keyed binary masks, and one requested propagation frame per call.
That last boundary lets ROZT retain SAM2 temporal memory while checking cancellation and publishing
progress between slices. ROZT now has bounded temporary-volume sessions and typed endpoints to
start a range/direction propagation, inspect progress and available slices, fetch each slice through
the binary SAM preview codec, apply revision-checked point/box corrections, and cancel between
slices. The SAM toolbar now provides the range, direction, progress, current-z preview, correction,
and cancel controls; it keeps the previous preview visible while a correction runs. Drawn masks
are applied over the current prediction in Blockflow, including add/subtract/erase, then fed to
SAM2 without exposing Candle types. **Accept 3D** atomically publishes the propagated uint64 volume
and calibrated native object table. The browser now keeps every available propagation mask and
draws a depth-stacked volume preview over the 3D pane; a correction progressively replaces the
prior revision's slices, so the old preview does not disappear while replacements load.
Propagation sessions are identity-bound across every endpoint; a UUID from another login is
reported as missing rather than exposing temporary prompts or masks.

Cellpose and StarDist can now be registered with fixed executable and model paths. Their typed
payloads are shared by browser, server, and runner; manifests hash executable, model directory/file,
and optional weights; the runner revalidates all identities and constructs argv directly. Both
Blockflow executables emit their real block grids to the durable progress stream. Local jobs run in
their own process group so cancellation also terminates the model child, and attempt-owned locks
and markers drive restart-safe cleanup. The Jobs page shows their forms only when configured. Their
Blockflow environments now derive the actual cache and planner budget from the immutable job memory
profile and return observed execution and cache/source-I/O counters in validated result provenance.
Real model execution and an actual SLURM deployment remain to validate.

The job catalog now includes `labels.measure`. Its strict shared payload names an existing label
and output table plus channel/timepoint and replacement policy. The process runner scans uint32 or
uint64 labels through Blockflow, publishes a calibrated native spatial table atomically, streams a
one-task Blockflow progress record, and marks staging/published output with the immutable job ID so
cancellation cleanup is safe. The Jobs page exposes the form. A focused release test verifies the
row, physical area, and owner marker; the live catalog exposes the new definition and runner digest.
Replacement uses a job-ID-scoped backup: cancellation removes an owned new table and restores the
pre-existing table if interruption lands between the two atomic renames. A focused server test for
that edge passes. Six older route fixtures were updated with isolated temporary auth/job services so
the server test target once again compiles with the current `AppState` shape.

The release server and page are running on `0.0.0.0:9876` with the Teresa recursive dataset root,
persisted state under `/tmp/rozt-state`, and the SAM2.1 Hiera Tiny checkpoint.

## 2026-09-30 — toggle review, exact gating, and pane layouts

`docs/design/GATING_TOGGLE_DESIGN.md` is implemented. Segmentations are first-class label/table pairings;
object IDs remain exact `u64`; source `toggled`/`deleted` columns and a Zarr v3 review overlay form
durable logical state. The server uses a writable user-state sidecar by default, so read-only
datasets work. Mutations reload under an OS file lock, compare revisions, fsync their replacement,
and recover an interrupted swap. Markers and label masks share All, Toggled, and Gated filters.
Labels-only results support sparse ID review without scanning the mask.

The Gate pane provides exact 1D range and 2D rectangle/polygon membership, deterministic sampled
points, a full-population density grid, click-to-centre navigation, and atomic replace/include/
exclude updates through revision-bound gate tokens. The five design presets and persisted draggable
splits are active, including real 2D gate and line-profile panes. Exports cover all/toggled/gated/
deleted populations with provenance. Whole segmentation results use a recoverable trash journal.
The UI polls review revisions across clients, aborts superseded gate plot requests, and invalidates
only the changed result. Shared strict query types in `newvolim-protocol` prevent silent camel-case
contract drift. Native `ngff-object-table` Zarr tables are read directly.

Evidence: server feature-store tests 9/9, UI tests 15/15, residency tests 4/4, wasm32 check,
release server build, and release Trunk build pass. A live audit on port 9877 verified the
camel-case `toggledOnly` route (IDs 2 and 3 only), exact item inspection, delete/restore revisions,
stale gate-token HTTP 409, gate apply/undo, non-duplicated provenance export, review persistence,
and trash/restore persistence. Headless Chromium mounted the release page and showed the recursive
40-dataset tree. Full legacy server/portable suites still have their known missing external
fixture failures.

The rebuilt server is running on `0.0.0.0:9876` with
`--allow-root /husky/otherdataset/teresa --dataset-dir /husky/otherdataset/teresa`; the user
explicitly authorized exposing this data. Health, page, and dataset discovery returned HTTP 200.

## 2026-09-19 update — read this first

Every item on the previous "Immediate next action" list is done; the detailed per-item notes
are kept below it. What a fresh session needs to know:

**Three defects in the Vulkan path were found and fixed today, all by finally comparing the
portable DVR against Palace's own raycaster** (STAGE0 "The empty first-opacity surface: root
cause and fix" and "The Vulkan comparison, and what it found"):

1. The paired first-opacity attachment was `+infinity` for every real dataset: `raycaster.glsl`
   recorded `t` after `update_state` had replaced it with the NaN `T_DONE` sentinel.
2. It was then entry-relative: the march starts at the box entry. The entry/exit pass now writes
   each entry's camera distance into the record's fourth component and the raycaster adds it.
   The attachment is a distance **from the camera**, as `newvolim-render` always said.
3. The Vulkan DVR composited exactly one sample per ray: `ray_distance == INF && update_state(…)`
   short-circuited compositing after the first contribution. Every server frame since the
   attachment was added had been a first-hit rendering.

**And one in the desktop:** Palace fits its camera in *physical* units, but both portable routes
treated the ray as voxel coordinates and applied the layer scale again. On the anisotropic
fixture that put the eye inside the box. `demand_world_ray_from_camera` adds only the
translation; `portable_camera_rays_xyz` divides by the level-zero spacing. Level selection was
re-derived on the corrected camera. The legacy pick bridge had been right all along.

**Pick and display now share one frame per route** (`direct_route_frame`, `scene_route_frame`),
and the webview's volume canvas is wired to the scene route, so the demand-driven frame is what
users see and click against.

**Later on 2026-09-19 (TODO2 items):** transfer-function control (session, desktop, page,
server); the portable host extracted into `crates/newvolim-portable` and the server rendering
volume frames through `scene_route_frame`; multi-layer scenes (`add_portable_image_layer`,
per-layer datasets and levels in the demand route); and the browser rendering the whole scene
itself from a server-packed `/portable/scene` packet with the desktop's shader. STAGE0 entries
from "Transfer-function control" onward.

**Latest (2026-09-19, evening): real compressed stores render.** Chunk reads go through
`zarrs` (`newvolim_io::read_array_region`), so blosc/zstd/gzip/crc32c, Zarr v2 with either
separator, NGFF 0.5 `attributes.ome` roots and nested array paths all work; two public images
referenced by `omezarr_viewers-rs` (IDR `6001240.zarr`, ome-zarr-scivis `backpack.ome.zarr`)
are mirrored under `/big/henriksson/omezarr-public/` and render through `portable-demand` in
under half a second at 256×192 (release). STAGE0 "Compressed and NGFF 0.5 stores read through
`zarrs`". The frame API is camelCase (`orbitX`, `orbitY`); snake_case keys are silently
ignored. Remote (`http`/`s3`) opening is still not built.

**2026-09-20: the web interface is rebuilt** in the style of `omezarr_viewers-rs` (Leptos,
Rust; `crates/newvolim-ui/src/{api,cube,app}.rs`, `scene-webgpu.js`, `style.css`): dataset
browser, 2×2 slice grid with crosshair and orientation box, 3D pane (server frames or the
browser's own WebGPU render), layer cards with channel controls, `?dataset=` deep links. It
talks only to `newvolim-server`. On the way three backend defects were fixed: orthogonal
frames now come from the portable session (CPU slices at the finest level that fits the
pages) instead of Vulkan; the CPU slicer's XZ/YZ planes were transposed and truncated; and the
demand route now coarsens its level instead of refusing panes larger than ~256 px. STAGE0
"The web interface, rebuilt". Build the page with `trunk build --release` in
`crates/newvolim-ui` (no `wasm-opt` offline; `data-wasm-opt="0"`). Verify in a browser with
the other repo's CDP driver (`scratchpad/shoot.py` pattern), not with `--virtual-time-budget`.

**See-through depth:** `LocalSession::depth_scale` multiplies the opacity reference of every
route; `GET/POST /v1/datasets/{d}/settings {depthScale}`; the page's "Scene → Depth" slider
(STAGE0 "See-through depth").

**Slice panes** pan by drag and zoom by wheel about the cursor; the crosshair is the pane's centre
(`focus`, continuous; `crosshair` its floor) and is not drawn (STAGE0 "Slice panes are 2-D
cameras"). Depth moves via the axis sliders, the orientation box or another pane's pan.

**3D camera:** the page accumulates a unit XYZW quaternion. Each pointer move rotates around
the camera's current screen axes at 0.01 rad/px, so vertical turns pass the poles and later
horizontal drags still work. The same orientation reaches socket frames and browser residency
plans; slice panes keep their separate pan and zoom controls. Older clients can still use the
`orbitX`/`orbitY` turntable controls (STAGE0 "The 3D camera uses local rotations").
The 3D wheel now lowers camera distance when scrolled toward the screen. A drag or wheel burst
uses a half-width, half-height preview; a full-size frame follows 180 ms after input stops.

**Client-side residency (2026-09-20):** the page's "WebGPU" renderer runs the demand loop itself
(`crates/newvolim-residency`, pure; `palace-core` now builds for wasm32; the scene dispatch
code lives in `palace_core::gpu`) against `GET …/portable/plan` and
`POST …/portable/chunks`, expanding the plan's fitted camera into rays locally, fetching only
missed chunks and caching them across frames. Pinned
by a CPU oracle (client dispatch == server dispatch, word for word) and an adapter parity test
(client loop frame == server demand frame). The browser leg itself is unverified on this host
(headless Chrome has no WebGPU adapter); it falls back to server frames with a notice. STAGE0
"Client-side residency". GPU storage and readback buffers now survive browser passes and camera
moves, growing only when needed; a lost device clears them with its pipeline.

**Performance (2026-09-20, STAGE0 "Why the 3D renderers are slow" and "The renderers, faster"):**
a 560×406 server frame on the IDR image went from ~275 ms to ~90 ms: the level choice is
budget-aware (`demand_scene_levels_fitting`), decoded chunks are cached per session
(`SessionChunkCache`, 512 MiB), the socket PFM is sent only with `depth: true`, and the page
keeps one WebGPU pipeline and reuses its buffers. The browser now generates rays from the plan;
the plan route skips the server's per-pixel ray generation and the 7 MB ray response. A
far-face rounding bug in the shader (chunk index `dims`) was found and clamped.
The fitted camera basis lives in the nested `palace-dev/palace-frame` working tree; keep that
change with the outer tree. Exact ray-word parity is pinned after JSON for three cameras at two
levels on the anisotropic fixture.

**Latest full-size optimization (2026-09-20, STAGE0 "Full-resolution frame cost and image
transport"):** demand frames cache packed pages (256 MiB) and reuse their word storage; GPU
upload avoids a ~19 MB CPU copy; display frames skip pick-ray conversion and empty annotation
composition. Alternating warm 560×406 HTTP requests measured 55.5→35.5 ms for IDR and
45.1→35.9 ms for Backpack, with identical PNG hashes. Chromium's own `send`→`onmessage` timing
puts socket delivery about 3–5 ms beyond rendering locally. Python WebSocket and CDP network
events had falsely suggested an 80–100 ms transfer delay. Lossless WebP compressed these images
further but encoded much more slowly in a standalone codec comparison, so PNG remains the
measured choice for this local path. The server should stay on `0.0.0.0:9876`.
The test datasets were moved out of the checkout: use
`--allow-root /husky/otherdataset/teresa`, with `cells3d` at
`/husky/otherdataset/teresa/newvol-test/cells3d-anisotropic.ome.zarr` and
`gradient` at
`/husky/otherdataset/teresa/newvol-test/two-channel-gradient.ome.zarr`.
The live registry also includes `2079_R1`, `2079_R2`, `2079_R3`, `2079_R4`
and `2079_merged_registered` from that root. These stores are 2D NGFF
`[c,y,x]` pyramids. The portable session now admits a missing Z axis as a
singleton physical slice, and orthogonal level selection also checks that its
largest output plane fits one Palace page for the noninteractive slice API. The
interactive 2D socket now selects the coarsest admitted pyramid level that still
provides one source pixel per physical screen pixel at the pane's current zoom;
it decodes only chunks intersecting the visible viewport and returns a pane-sized
image. Level choice is independent per plane and no longer limited by fitting the
whole level into four pages. At 64× on R1, 150×100, 300×200 and 600×400 physical
panes select XY levels 4, 3 and 2 respectively; a warm 300×200 response was 45 ms.

**Feature layers (2026-09-22):** ROZT discovers NGFF `labels/*` and `tables/*` beside
the image. Label IDs remain unsigned integers through picking and tile rendering, including
IDs above 2^24; overlays support hashed or `image-label` colors, outlines, opacity, selection,
and isolation. Coordinate CSV/Parquet tables render visible, z-faded objects with numeric
filters, column coloring, and exact row inspection. Label-ID CSV/Parquet feature tables paint
and filter their matching label image. `image-label.properties` and dataset-local
`atlas.jsonl`, `ontology.jsonl`, or `ABA_annotation_last.jsonl` supply region names, and the
Regions action counts an object table by label ID using a tiled label-read cache.
Object layers now start hidden. A viewport above 100,000 objects returns no points and asks the
user to zoom in; the server never retains more than the requested number while counting a dense
view. Navigation requests wait 140 ms and stale requests cannot replace a newer result. Numeric
CSV object tables are imported once into a validated `.rozt-object-cache` sidecar with contiguous columns and
a persisted flat spatial grid; read-only datasets retain the CSV fallback. On the merged Teresa
dataset, first import of Cellpose (490,379 rows) plus StarDist (404,695 rows) took 5.2 s in debug;
a clean cache-backed restart took 0.66 s. A full Cellpose extent was rejected with zero returned
points in 40 ms, while a 1,000×1,000 viewport returned 584 objects in 19 ms.
After the user explicitly approved unauthenticated network exposure of these datasets, the rebuilt
release server and page were started on `0.0.0.0:9876`.
Label tiles now retain the last completely decoded set while a new pyramid level loads, then swap
the complete level at once. Their transparent pixels no longer inherit the generic tile's dark
CSS background. Layer opacity is applied by browser compositing, so the slider changes alpha
immediately without regenerating label PNGs; label ID zero remains RGBA zero.
Hovering the XY pane now inspects visible label layers after a 60 ms settle and prints each
nonzero label ID, plus an atlas name or acronym when available, in the bottom status bar. Stale
hover replies are discarded and leaving the pane clears the readout.
Object-table markers now render into one high-DPI canvas instead of one SVG circle per object.
The canvas redraw preserves fixed screen-space marker size, filters, measurement coloring,
opacity, rings, selection highlighting and viewport culling. On `yolo-dapi`, representative
server queries were already 2–5 ms; a 2,000×2,000 viewport returned 2,933 objects and 280 KB of
JSON, identifying thousands of SVG nodes and their reactive reconstruction as the immediate
client bottleneck. Editable annotations remain in the SVG overlay above the object canvas.
The object card distinguishes rows loaded from markers actually drawn when filtering or viewport
clipping makes those counts differ. An independent CSV scan over the measured 2,000×2,000 YOLO
viewport found 2,933 rows, exactly matching the spatial-index query; all 2,933 centers were also
unique at whole-pixel precision. Apparent undercounting at lower zoom is therefore primarily
visual overlap, and the user confirmed the count becomes plausible at higher zoom. The object
cutoff was subsequently raised from 5,000 to 100,000. A 10,000×10,000 `yolo-dapi` viewport
returned all 41,137 rows as 3.94 MB of JSON in 69 ms warm (0.92 s on the first measured request),
while the full 468,345-row extent still returned the 44-byte dense response in 13 ms.

**3D TIFF imports (2026-09-29):** `img2omezarr` in the adjacent repository now defaults to
64×64×32 chunks, Zstd level 3 and average downsampling. Its generated pyramids coarsen axes
according to physical voxel spacing: anisotropic stacks retain coarse axes until the finer axes
catch up, then coarsen all three. All 25 TIFFs in `teresa/nedal_data/raw` and both PBMC OME-TIFFs
in `teresa/single/raw` were converted one TIFF per store. All 27 outputs passed shape, dtype,
chunk, transform and coarsest-level metadata validation; ROZT also decoded a representative
coarse tile. The image group is at `<store>/0` because `img2omezarr` writes the standard
bioformats2raw container layout. The server now accepts repeatable `--dataset-dir DIR` arguments
and recursively discovers actual NGFF multiscale image groups. It prunes array chunk trees and
does not list child label pyramids; generated names encode the relative path, while an explicit
`--dataset NAME=PATH` alias suppresses the discovered entry for that same path. A local scan of
the Teresa root found 39 images, including all 27 imports, and opened a Nedal channel successfully.
The user explicitly approved external exposure of the recursively discovered Teresa datasets.
The public server now combines `--dataset-dir /husky/otherdataset/teresa` with the eight old
explicit aliases, preserving existing links while exposing all 39 discovered images. Dataset
discovery also returns safe relative path components; the front-page browser renders these as the
actual disk directory hierarchy while route keys and deep links remain stable. Directories start
collapsed, the compact left-aligned browser can expand them independently, and its Rescan button
calls `POST /v1/datasets/rescan` to atomically replace the live registry. Clicking ROZT returns to
the browser without closing the current dataset; opened datasets remain available as tabs.

**Scalar image types (2026-09-29):** portable admission now supports Float32 directly and converts
Float64, signed integers, UInt64 and booleans into display-safe Float32 or unsigned page words.
The scalar encoding reaches Palace's CPU scene and WGSL scene metadata, so float bits are
classified as numeric float values. Float or signed datasets without an OMERO window sample a
bounded coarse level and start at its 1st/99th percentile. Verified on all three Teresa Float32 EM
stores: `Position_3_AreTomo` opened at 14.25–20.14, both TS stores at 0.617–0.794; a 96×96 AreTomo
volume and sharded TS_01 volume both rendered successfully.
Time-series datasets now expose a T slider; the selected timepoint reaches every server and
browser render path, and decoded-chunk and packed-page cache keys include T. Orthogonal panes
show scale bars from the finest NGFF spatial calibration. Channels without an OMERO display
window use their full dtype range when that range is finite; Float32/64 and signed types use the
bounded coarse-level percentile sample above. For the uint8 Teresa channels the initial window is
`0–255`.
The socket response reports `pyramidLevels` and every pyramid shape; the UI status
displays the selected levels. The 2D zoom has a 0.25× lower bound and no upper bound.
After the first viewport frame, a 2D view switches to progressive source-aligned PNG tiles.
They are normally 512×512 source pixels; after level zero becomes magnified, the shared
XY/XZ/YZ and Analysis pane path selects 256, 128, or 64 pixel tiles so a request does not decode
and encode a large off-screen area. The tile edge is part of the immutable URL and the server
accepts only those four cache-stable sizes. The page chooses the coarsest level that supplies one source
pixel per physical display pixel, requests only tiles intersecting the viewport, and
lets the browser's immutable HTTP cache retain visited tiles. While missing tiles load,
the last complete viewport is translated and scaled into its current position. Pan and
zoom no longer enqueue whole viewport frames once this tile path is active. Channel
edits use a new tile URL generation after the final accepted edit. The server's decoded
chunk cache backs both frame and tile routes. At 1000×, R1 selects level zero. A live
512×512 level-3 R1 tile was 42 KB and took about 60 ms to render from the warm session.
Dataset image revisions now stop metadata discovery at Zarr array nodes. This avoids descending
through v3 `c/...` chunk keys: on a cold Nedal Analysis source, descriptor latency fell from
3.7–4.6 seconds to 158 ms while preserving the prior revision digest.
Tiles use fixed source-level coordinates inside one transformed parent and are keyed by
their immutable URL. An in-level pan changes only the parent matrix; a pyramid transition
removes the old image nodes before inserting the new level. This prevents the browser from
displaying an old bitmap at a new level's position while its replacement decodes. New tile
elements stay transparent until their PNG `load` event; the transformed viewport fallback
remains visible below them, and ready tiles replace it progressively. Their dark backing is
applied only once loaded, preserving correct alpha compositing without a black loading flash.
The tile layer is double-buffered: the most recent *fully loaded* pyramid level remains below
the active level until every visible replacement tile loads, then retires. Rapid level changes
therefore keep the last complete level rather than falling back to the initial low-resolution
viewport or promoting an incomplete intermediate level.
For a dataset whose Z extent is one, the page starts in XY and hides Grid, XZ, YZ, 3D,
renderer, camera reset, Z position, 3D status and volume depth controls. Opening a dataset
requests its orthogonal metadata first, so a 2D dataset never speculatively queues a volume
render. The provisional grid stays mounted but invisible during that request; after the response
selects the final layout, the page waits for an animation frame, remeasures the pane, and then
reveals it. This prevents the Grid-to-XY control jump and stale pre-hide pane geometry.
Live checks rendered an R1 volume
PNG and XY/XZ/YZ PNGs; headless Chrome listed all five and loaded R1 at
`66048×157440×1` without an error.
R1 is `uint8` and has no OMERO display window. Channel defaults now follow the
array dtype (0–255 for `uint8`, 0–65535 for `uint16`) instead of always using
16-bit range; the former made R1 approximately 256 times too dark while its
annotations remained visible. The overlapping contrast range was replaced by
separate full-width Black and White sliders with 20 px drag targets. A live R1
XY frame had 139,891 nonblack pixels of 634,680, ranged 0–255, and Chromium
pointer drags moved the controls from 0→51 and 255→188 before restoring 0–255.
Channel color defaults now match `omezarr_viewers-rs`: one channel is white;
multiple unnamed channels cycle green, magenta, cyan, yellow, red and blue;
OMERO colors take precedence, then known dye/stain names, and repeated colors
move to the first unused palette color. Live R1 defaults are DAPI blue, 488 green,
Cy3 orange and Cy5 magenta.
The channel panel also carries each layer's OMERO channel `label` through the
session API and displays it verbatim. Missing or blank labels fall back to the
human-oriented `Channel 1`, `Channel 2`, and so on. R1 exposes its four metadata
labels (`DAPI-5060C-ZHE-ZERO`, `LED-FITC-A-ZHE-ZERO`, `LED-TRITC-ZERO`,
`CY5-4040C`).

**Line profiles:** the XY toolbar has a temporary `Line profile` tool modelled on
the old viewer. Dragging keeps the measurement line visible and opens a closeable
raw-intensity plot for every enabled channel, using channel names and colours. The
server samples the pyramid level currently appropriate for the pane, caps the line
at 1,024 samples, and reads only crossed chunks through the shared session cache.
The endpoints, pixel distance and Z selection remain in level-zero voxel coordinates;
the server also transforms both endpoints through NGFF level-zero metadata and returns
the physical distance and shared XY unit. Both lengths are printed on the image line and
in the plot (`64964.4 px · 21113.42 µm` in the live R1 browser check).
The plot is an absolute overlay above the bottom controls; it does not enter the
viewer flex layout, so opening it cannot resize a pane or invalidate the image and
annotation transforms. A live R1 browser check kept both the XY pane rectangle and
an existing annotation path byte-for-byte unchanged across a profile drag.

The XY tools use compact SVG glyphs with full tooltip names. Rectangle and ellipse are
filled; freehand region and freehand line share the same contour, with only the region
filled; the profile glyph is a small ruled line. X remains
a horizontal slider below the view, Y is a vertical slider at the right edge, and
neither shows a redundant voxel-number readout; Z keeps its slice-number readout.

**2D and 3D display controls are separate.** Each channel has a compact two-thumb 2D contrast
range. Its entire track handles pointer capture: dragging follows the selected endpoint and a
track click moves the nearest endpoint. The resulting windows travel in immutable tile URLs and
do not mutate the session transfer used by 3D. Volumetric datasets show a second compact 3D
contrast range. Enabled state, colour and opacity remain shared. The 3D ray-depth control spans
the full 0.05×–100× logarithmic range on a 240 px track and also accepts a numeric value.

**Depth control:** the 3D scene's logarithmic Depth slider now reaches 100× (session accepts
0.05×–100×); its prior 10× slider ceiling was too shallow. The slice-axis sliders are separate.

**Close-camera speed (STAGE0 "Zoomed-in 3D frames"):** zoom 0.5 previously ran two rejected
full-size feedback passes before the fitting level's two passes. A sparse probe using exact
full-frame rays now rejects levels only when that subset alone exceeds four pages; a whole
level that fits renders in one pass even when zoomed in. At 560×406, alternating old/new
servers measured 169.7→129.7 ms (IDR) and 126.7→82.3 ms (Backpack) at zoom 0.5, with
identical PNGs. The remaining close-view cost is render work, not localhost transfer.
The default server renderer now plans a whole level up front when it fits, skipping one feedback
GPU pass; native ray generation is parallel above 65,536 pixels. On the release adapter, a warm
560×406 frame is 53 ms IDR / 47 ms Backpack, and its 280×203 interaction preview is 26 / 22 ms
(from 75 / 65 ms before this pass; STAGE0 "Faster 3D interaction and wheel direction").
Live preview medians were 18 / 21 ms; a headless browser wheel-up event sent a half-size frame
at zoom 0.909 then a full-size frame at the same camera after the settle delay.

**3D center follows 2D focus:** `Session.focus` is a continuous XYZ voxel point used by the
slice panes. The UI sends it as normalized `focusXyz` for both socket frames and browser scene
plans. `camera_for_volume` converts it to physical ZYX coordinates using the reference volume's
shape and spacing, then orbits around that point with the existing quaternion orientation.
Changing a slider or panning a 2D pane updates the 3D view; continuous pans use the interactive
preview and settle at full size. Older clients that omit `focusXyz` retain the volume center.

**Both the demand route and the browser packet coarsen their level** until it fits the four
pages (`coarsen_levels`, `full_level_scene_inputs_fitting`); a pane-sized browser frame is
tens of MB of packet per camera move (STAGE0 "The browser packet coarsens its level too").

**Single port:** `newvolim-server --page-dir crates/newvolim-ui/dist` serves the page beside
the API; the page defaults its server URL to its own origin. No Python anywhere in the
deployment. STAGE0 "One port: the server serves the page".

**The comparison now runs as a pinned test**, `compare_desktop_portable_and_server_renderers`
(desktop, `--ignored`): matched transfer, unshaded, level zero on both sides. Identical hit set;
depth agrees at every pixel to a constant `−0.224` explained by Palace skipping its on-face
sample; opacity within 3%; Palace's 8-bit truncating state biases its hue, the portable pass
returns the transfer's hue exactly. The three picker tests that used to accept `None` now place
annotations behind and in front of each route's surface.

**§9.3.1 item 5 is complete:** `PortableAffineResampleLayout` is the transform-compatible
resample with explicit rounding, affine and border, held to Vulkan's `resample_transform`.

### Immediate next action

Nothing is blocked. Ordered by value:

0. **The Tauri desktop must host the server.** The page invokes no Tauri command any more
   (`webview_talks_to_the_server_routes_and_invokes_no_desktop_command`), so the desktop
   webview shows the new page but has no backend. Run `newvolim-server`'s router in-process
   in `newvolim-desktop` (bind `127.0.0.1:0`, point the webview at it, or serve through a
   custom protocol) and delete the page-side Tauri commands that then have no caller. Until
   then use the browser against `newvolim-server --page-dir`.
0b. **Remote stores** (TODO2 item 1). The read path is `zarrs` now, so `zarrs_opendal` or
   `zarrs_object_store` behind a feature gives `http(s)://` and `s3://` without touching the
   session; the metadata readers for remote and S3 already exist in `newvolim-io`. Until then
   the mirror script in the session scratchpad (`mirror.py <store-url> <dir>`) is how a public
   store gets onto disk.

1. ~~**Decide the pick-versus-display surface.**~~ **Done.** Each route now has one function
   that decides its frame (`direct_route_frame`, `scene_route_frame`) and both the render
   command and the pick command consume it, so the occluding surface is the one on screen by
   construction. Along the way: the UI (`index.html`) displays and picks through the **direct**
   route — the demand-driven scene command is not wired into the UI, contrary to what this
   file said; Palace's page DVR admits no fitted-camera packet on the fixture, so the direct
   route is the native recorder's; and that route's transported PFM carried voxel-unit
   distances (`260.7` for a physical `75.5`), now converted per ray. STAGE0 "Pick versus
   display: one frame decision per route".

   **And the UI is wired to it:** the volume canvas renders through
   `render_native_portable_scene_camera_draw` and picks through
   `pick_native_portable_scene_annotation` (`NEWVOLIM_NATIVE_VOLUME_COMMAND` /
   `…_PICK_COMMAND` in `index.html`; `dist/` rebuilt with `trunk build`). Pinned by
   `webview_volume_canvas_is_wired_to_the_scene_route` and
   `scene_render_command_payload_is_the_webview_contract_over_the_route_frame`. The page's
   chunk-region fields are now inert for the volume (only the scene route's fallbacks read
   them); removing them from the page is cleanup, not a contract change. STAGE0 "The webview
   now shows the demand-driven frame".
2. ~~**Decide the voxel-centre convention.**~~ **Done: voxel-centred everywhere.**
   `layer_world_box` is the one place the desktop builds a layer box (`origin − 0.5` to
   `origin + dims − 0.5` voxels); `newvolim-render`'s ray interval and both native shaders match.
   An annotation at voxel `i` is now drawn where voxel `i` is painted; the depth offset against
   Vulkan dropped from `−0.224` to `−0.076` (the remaining part is Palace's own corner-box entry
   face). Invariant test plus four re-derived pins, mutation-checked. STAGE0 "The voxel-centre
   convention, stated once".
3. ~~**Scheduler selection of the affine resample.**~~ **Done.** `select_resample_transform`
   (with `portable_resample_transform_admits` and `portable_resample_affine_dynamic`) takes the
   portable affine path for an admitted lossless page and keeps Vulkan otherwise; `py-palace`'s
   `resample_transform` goes through it, as `rechunk` already did. The LOD builder stays on
   Vulkan on purpose (generic element type, volumes past one page). Identity-observable test,
   spike runtime test, mutation-checked. STAGE0 "Scheduler selection of the affine resample".
4. ~~**Palace's 8-bit state truncation.**~~ **Done.** `from_uniform` rounds. Palace's mean
   alpha now equals the portable pass's (207.7 vs 207.3) and its green bias against the
   transfer's hue is +0.47 levels (was −11.9), asserted in the comparison and mutation-checked.
   STAGE0 "Palace rounds its 8-bit state".

**Everything on this list is done.** What remains is not a defect list:

- Commit: the outer repo's changes and `palace-dev`'s (raycaster, entry/exit pass, colour,
  affine resample, selector) are uncommitted in their two repositories.
- Cleanup: the page's chunk-region plumbing (`newvolimNativePortableRegion`) is inert for the
  volume now that the scene route is wired; remove it when convenient.
- Speed: the desktop adapter suite re-renders the demand frame per pick; ~15 s today, but the
  pick tests could cache the route frame if it grows.
- Deferred acceptance gates unchanged: browser, Apple and Windows/D3D12 adapters cannot be run
  from this host.

Not worth doing: multi-layer demand (the session cannot hold more than one image layer).

### Evidence commands (all `--test-threads=1`)

```text
cargo test --offline -- --test-threads=1
cargo test --offline --manifest-path crates/newvolim-desktop/Cargo.toml -- --ignored --test-threads=1
cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-core -- --test-threads=1
cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-frame -- --test-threads=1
cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-wgpu -- --include-ignored --test-threads=1
cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-wgpu-spike -- --include-ignored --test-threads=1
```

Builds: the `stable` toolchain moved to rustc 1.98.1 on 2026-09-19, invalidating the caches in
`target/` (102 GB) and `palace-dev/target/` (31 GB); `.cargo/config.toml` sets
`CMAKE_POLICY_VERSION_MINIMUM=3.5` so `shaderc-sys` builds from source on current CMake; with
`/data` nearly full, this session built into `CARGO_TARGET_DIR=/big/henriksson/cargo-target/newvolim`.

The worktree is intentionally dirty and `palace-dev/` is its own repository (ignored here);
do not commit unless asked.

## 2026-09-18 continuation update

**Milestone complete: the Palace WGPU ordered-scene DVR pass has local-adapter parity with the
CPU oracle.** The per-frame CPU comparison guard has been removed. `docs/audits/STAGE0.md` carries the full
evidence block; the short version follows.

The blocking divergence was not the metadata/LUT layout. `SCENE_DVR_SHADER` now writes a bounded
24+4-word pixel-zero trace of its own decoded state, so a data-handoff fault is nameable instead
of appearing as a transparent frame. Reading that trace showed every decode step correct while
the composite was `NaN`: `pow(0.0, 1.0)` returns `NaN` on this driver, and a fully opaque
transfer entry makes the Beer-Lambert base exactly zero, where SPIR-V/GLSL leave `pow`
undefined but Rust's `powf` returns `0.0`. `step_corrected_alpha` now returns `1.0` for a zero
base — exact parity, not a tolerance. The same latent expression in `record_dvr_frame` and
`record_dvr_page_frame` is fixed identically; their fixtures only ever used alpha `128`, which
is why it stayed hidden.

What changed:

- `WgpuOperatorRecorder::record_dvr_scene_frame` returns the recorded frame directly.
  `record_dvr_scene_frame_traced` additionally returns the shader trace; `scene_divergence_report`
  is public so an unvalidated adapter (the deferred Apple/Windows gates) can name a failing
  decode step rather than reporting only a wrong frame.
- Two new opaque-entry regressions in `palace-wgpu-spike` cover `record_dvr_frame` and
  `record_dvr_page_frame`. Both were confirmed to fail without the fix and pass with it.
- The desktop annotation-free scene route no longer renders every frame twice: the CPU oracle is
  evaluated only when adapter acquisition or recording fails
  (`palace_portable_scene_camera_draw_on_adapter`).

Do not re-add a per-frame CPU comparison. The desktop no-adapter/error fallback is the intended
safety boundary.

## Scene picking now uses Palace depth (2026-09-18)

`portable_scene_pick_depth` in `crates/newvolim-desktop/src/main.rs` reads the occluding distance
from Palace's ordered-scene attachment, falling back to the native renderer only for
Palace-inadmissible packets or a host without an eligible adapter.

Be precise about why this matters, because it is easy to get wrong: **both** renderers already
keep depth volume-only — the native shaders colour-composite a covered annotation but never write
it into `ray_distance` — so an annotation could not occlude itself either way. What actually
differs is the first-opacity rule. The native pass records `travelled` at the step where
*accumulated* opacity first reaches `0.01`; Palace records the step-centre distance of the first
sample with *any strictly positive* opacity, which is the oracle-defined, parity-tested rule.
Routing the picker therefore moves the occlusion boundary, it does not just relocate the
computation.

This also fixed the reason the Palace scene route was almost never actually taken: the desktop
adapter rejected the whole packet when *any* ray missed the admitted scene AABB, and a framed
camera always has such pixels. A missed ray is now admitted as a degenerate `near == far`
interval — already valid for `PortableRayInterval`, carrying no samples, and rendering as a
transparent pixel with `+infinity` depth on both the oracle and the shader. Do not reintroduce
whole-frame rejection for a missed ray.

`portable_scene_pick_depth_is_palace_volume_depth_and_occludes_behind_annotations` pins this
against the committed fixture: it asserts the packet contains both an opacified and a missed
pixel, that the picked depth equals the Palace attachment word exactly, and that an annotation at
half the first-opacity distance is selected while one at one-and-a-half times it stays occluded.
The older `native_portable_scene_picker_uses_ordered_scene_renderer_depth` smoke is **not**
routing evidence — its assertion passes either way.

## Palace owns annotation compositing (2026-09-18) — §9.3.1 item 3 complete

Palace now owns **both** passes of an ordered scene frame. `PortableAnnotationCompositeInput` in
`palace-core::gpu` carries a rendered frame plus up to 4 096 ordered projected primitives, with
`composite_cpu()` as oracle; `WgpuOperatorRecorder::record_annotation_composite` is the matching
compute pass, reachable through the recorder trait. `render_native_portable_scene_camera_draw` no
longer branches on `annotation_words.is_empty()` — an empty packet is simply a no-op composite.

Three semantics are deliberate; two differ from the viewer's older pass, so do not "restore" them:

1. The first-opacity attachment is **returned unchanged** — it stays the volume's surface, which
   picking tests against. An annotation that wrote depth would occlude itself.
2. The **nearest** covering primitive wins, declaration order breaking an exact tie. The native
   pass let the *last* primitive in the packet win regardless of depth.
3. Colour is written as the record's **sRGB bytes directly**. The scene transfer LUT carries
   encoded sRGB, so the attachment is in that space; the native shaders linearize only because
   they target a linear RGBA16Float surface presented through sRGB.

Coverage and distance interpolation are the *meaning of the record*, not policy, and are kept
literally identical between oracle and shader — including the `1e-6` degenerate-triangle guard.

The desktop converts via the typed record, not the word stream:
`project_session_annotation_records` is the single projection feeding both
`project_session_annotation_words` and `palace_annotation_primitives`.

## §9.3.1 item 4: the desktop now renders from renderer-driven demand (2026-09-18)

`render_demand_driven_scene_camera_draw` renders an ordered scene frame with **no caller-supplied
chunk region**: the scene pass records the chunks it misses, the host plans, reads and uploads
exactly those, and the frame completes when it reports no misses.
`render_native_portable_scene_camera_draw` tries it first and falls back to the region-based routes
otherwise.

`demand_driven_scene_ignores_the_webview_chunk_region` is the evidence: three requests with
different `origin_xyz`/`extent_xyz` produce byte-identical frames, the frame actually contains
volume, and depth still pairs with colour.

The machinery underneath, all separately tested: `PortableChunkGrid` / `PortableChunkPlan`
(deterministic, sorted, `ExceedsPortableBound` rather than truncation), `PortablePageTable` and the
request table sharing one probing rule, `PortableChunkedChannel` addressing with clipped edge
strides, `PortableResidencyLoop` (lossy-but-monotone convergence, preview on exhaustion,
`Desynchronized` surfaced), `new_demand_resident` for the bootstrap frame, and
`select_portable_level` mirroring `sliceviewer::select_level`.

### Restrictions — real, not claimed away

1. ~~**One layer.**~~ **Lifted 2026-09-19.** `add_portable_image_layer(root)` binds a further
   OME-Zarr to its own layer and the demand route renders every visible image layer at its own
   level (STAGE0 "Multi-layer scenes"). The four-page budget across all enabled channels is the
   remaining bound.
2. ~~No per-frame level switching.~~ **Done.** `demand_scene_level` measures the footprint between
   two neighbouring centre pixels and feeds `select_portable_level`; the frame renders at the
   chosen level.

   The stated blocker — "needs re-admission without scene mutation" — was the wrong framing.
   **Nothing about a level is session state:** the source array and its transform are pure
   functions of the metadata and the level index, so `local_layer_render_requests_at_level`,
   `local_layer_chunk_plan_for_chunks_at_level` and `portable_level_transform` read a level without
   the session changing.

   **Two traps, both about where a measurement is valid.** A footprint measured at the eye is zero
   (neighbouring rays are coincident there), so it must be taken where the centre ray *enters* the
   volume — also the conservative end, since the footprint only grows with distance. And two rays
   clipped independently to the box have *different* near distances, so measuring both at one
   distance is unrepresentable: `demand_world_ray` returns an **unclipped** ray and clipping is the
   caller's step. Palace returns its ray in ZYX **physical** coordinates — *not* voxel
   coordinates, as this note first said and the code first assumed; see the 2026-09-19 update
   — so the axis swap and the translation-only mapping to the layer's world live once in that
   helper. An earlier attempt compared a ZYX ray against an XYZ box.
3. ~~An adapter per demand iteration.~~ **Fixed, twice.** The device is now owned by
   `LocalSession::portable_device` behind an `Arc<OnceLock<…>>`; five acquisition sites take a
   `&LocalSession`. A failed acquisition is cached as a failure rather than retried.

   **Do not move this back to a process-wide static.** The first version did, and a static is
   never dropped, so the device leaked and the graphics driver's `[vkps] Update` thread outlived
   process teardown: device-using tests segfaulted at exit 2–4 times in 10, while a test touching
   no device never did. A twenty-line probe confirmed it — drop a device before exit, 0/20 crashes;
   `mem::forget` it, 8/20. Session scope keeps the sharing that matters (every pass of a converging
   frame) and guarantees destruction before exit; the previously-crashing filters now run 0/15.

   Two routes were also rendering everything twice — the direct page-DVR and orthogonal-slice
   routes evaluated their CPU oracle *before* trying the GPU and discarded it on success; both now
   use it only as a fallback.

### The 2026-09-19 list, as completed

The previous four-item list is complete; what each found is kept below under "Completed this run".
These were the priorities for the day, highest value first, each now done:

1. ~~**Fix the empty first-opacity surface.**~~ **Done, root-caused, mutation-checked.** In
   `raycaster.glsl` the main sampling branch recorded `ray_distance = t` *after*
   `update_state(inout float t, ...)`, which sets `t = T_DONE` — a NaN bit pattern — when the
   sample saturates the ray. A saturating transfer (every real dataset through `red_ramp(0,1)`)
   saturates on the first contributing sample, so the recorded distance was NaN and the write
   guarded it to `+infinity`; the ball only passed because its samples never saturate first. The
   fix captures `sample_t` before the call, as the constant-chunk branch already did. Twelve GLSL
   lines; nothing else in Palace changed. Regression guards:
   `local_zarr_render_carries_a_real_first_opacity_surface` (palace-frame, un-ignored) and the
   server's `fixture_volume_response_carries_the_paired_palace_depth_attachment`, which now
   asserts finite distances instead of a PFM header. Both fail with the fix reverted. Full
   STAGE0 entry "The empty first-opacity surface: root cause and fix". The earlier eliminations
   remain valid and are kept there for their method.

2. ~~**Compare portable DVR against Palace's own Vulkan raycaster.**~~ **Done, and it found
   three defects — none in the portable compositor.** Full account in STAGE0 "The Vulkan
   comparison, and what it found". In short:
   - *Vulkan attachment was entry-relative.* The entry/exit pass now writes each entry's
     camera distance into the record's fourth component and the raycaster adds it; two
     slab-oracle guards in `palace-frame`.
   - *The desktop treated Palace's physical camera ray as voxel coordinates* (both portable
     routes; the legacy pick bridge was right). `demand_world_ray_from_camera` now adds only the
     layer translation; `portable_camera_rays_xyz` divides by the level-zero spacing. Level
     selection was re-derived on the corrected camera. Two pinned CPU guards.
   - *The Vulkan DVR composited one sample per ray* — the `&&` guard short-circuited
     `update_state` after the first contribution. Every server frame since the attachment was
     added was a first-hit rendering. Fixed at both sites.
   The comparison is `compare_desktop_portable_and_server_renderers` (desktop, `--ignored`):
   matched transfer, no shading, level zero on both sides via the new
   `palace_frame::CameraRenderOptions` and `render_demand_driven_scene_camera_draw_at_level`.
   Result: identical hit set; depth agrees at every pixel to a constant `−0.224` (Palace skips
   its on-face sample; bounded by one step); mean alpha 202 vs 208; Palace's 8-bit truncating
   state biases its hue, the portable pass returns the transfer's hue exactly. Asserted, with
   five mutation checks.

   **Also done:** the three picker tests that had accepted `None` now place an annotation
   behind their route's first-opacity surface (must be occluded) and one in front (must be
   found at its distance), mutation-checked by ignoring depth — STAGE0 "The picker tests now
   pick something".

   **Open, in priority order:**
   - The two portable pick commands read depth from a region-bounded static packet (chunk
     `origin_xyz`/`extent_xyz`) while the desktop displays the demand-driven scene over the
     whole level, so a pick can disagree with the screen wherever the displayed frame has volume
     the packet does not. Pre-existing; decide whether picking should run against the demand
     route's own frame.
   - The desktop's layer box is corner-based (`[translation, translation + scale × dims]`) while
     Palace centres voxel `i` at `i × spacing`; the portable grid is therefore shifted half a
     voxel from Palace's. Measured as harmless in the comparison (the hit set is identical and
     the depth offset is fully explained by Palace's skipped face sample), but it is a convention
     to decide, not to leave implicit; it touches picking and annotation placement too.
   - Palace's `from_uniform` truncates its 8-bit progressive state, which loses weak-channel
     colour. Recorded, not fixed — a Vulkan renderer property, outside this migration.

3. ~~**The resample half of §9.3.1 item 5.**~~ **Done.** `PortableAffineResampleLayout`
   (palace-core `gpu`) states the three decisions explicitly — row-major affine `A · [g, 1]` on
   global output coordinates, `floor(p + 0.5)` rounding, `Repeat`/`Pad0` border — with a CPU
   oracle, the `resample-affine-nd` WGPU kernel, `portable_resample_affine_cpu` as the opt-in
   operator bridge, and `portable_affine_from_palace_matrix` for Palace's `[w, c…]` matrices.
   The oracle is held to Vulkan's `resample_transform` on a rescale and a translation under both
   borders; three mutation checks. `resample_transform` and the floor-nearest layout are
   untouched, and no caller is redirected. STAGE0 "Resample, the transform-compatible half".

   **Open from this item:** selecting the portable affine path for admitted pages (the LOD
   builder's `resample` still calls `resample_transform`) is a scheduler decision like the ones
   already made for floor-nearest resample and rechunk, and belongs with that selection logic.

Not worth doing: multi-layer demand. The desktop session cannot hold more than one image layer
(see restriction 1), so it is speculative work against no caller.

### Completed this run

### The 2026-09-18/19 four-item list, as completed

docs/plans/PLAN.md §9.3.1 items 1–4 are done. What follows is ordered by value, not by plan number; each is
independent, so a blocked item should be skipped rather than worked around.

1. ~~Kill the per-pixel dataset reopen.~~ **Done, and it was the biggest defect in this work.**
   `portable_camera_rays_xyz` opened the Zarr once per pixel. Release measurements on the committed
   fixture: 256x192 went from **16.15 s to 1.84 ms**, 64x48 from 1.315 s to 5.5 ms.
   `palace_frame::camera_rays_for_local_zarr` opens once;
   `batched_local_zarr_rays_match_the_per_pixel_path_exactly` pins it ray-for-ray so nothing
   rendered or picked can change.

   **Look for this shape again.** Twice now a per-pixel call has hidden expensive setup — the
   camera refit, then the dataset open — and neither was visible in the test suite, because
   correctness never depended on them. Only a measurement found either.

2. ~~Look at the pictures.~~ **Done, and it found a real rendering bug on its first run.**

   Palace corrected DVR opacity in the **wrong units**. Its own raycaster normalizes the step by
   the volume's physical diagonal before the 256x reference correction
   (`norm_step = step / diag` in `raycaster.glsl`); the portable path fed the *physical* step into
   `step_size * 256`, overstating the exponent by the whole diagonal — 48x on the committed
   fixture — and saturating 87.5% of hit pixels.

   The reference is now an explicit `opacity_reference` on every DVR entry point, with the
   correction `step_size / opacity_reference` and callers passing `diagonal / 256.0`
   (`portable_opacity_reference`). It cannot be folded into `step_size`, which must stay physical
   because it also sets the marching distance.

   **Why the suite could not catch it:** every fixture used `step_size = 1/256`, making the
   exponent `1.0` under any interpretation of the reference — the one value where the bug is
   invisible. `portable_scene_opacity_follows_its_declared_reference_length` now varies the
   reference and pins the exponent arithmetic.

   Remaining portable-vs-native differences are the native compositor's fixed `0.06` blend factor
   and its `0.01` first-opacity threshold, both designated legacy behaviour by docs/plans/PLAN.md. Palace is
   the correct side. `compare_portable_and_native_scene_rendering` is kept as a reporting test.

3. ~~§9.3.1 item 6 — desktop/server selection.~~ **Audited. Routes are consistent with the rule;
   underneath them is a serious pre-existing defect.**

   The server calls only `render_local_zarr_with_camera_attachments` and
   `render_local_zarr_orthogonal_at_png`, so it is permanently on the Vulkan fallback and never
   selects the portable route. The browser keeps independent camera/depth authority by
   construction — the server hands it *chunks*, not frames. Whole workspace passes, server 17/17
   including two real-Palace-render tests.

   **A real dataset renders colour with no depth at all.** On the committed fixture at 32x24,
   both local-Zarr entry points paint 484 pixels and report **0** finite first-opacity distances,
   while the procedural ball through the same reader reports 142. The camera is irrelevant; the
   volume source is what differs. The PNG+PFM contract promises a paired surface and the desktop
   picker's Vulkan fallback depends on it.

   Two tests could have caught it and each missed from a different side: the palace-frame one
   asserts a finite distance but only for the ball; the server one uses a real dataset but only
   checks the PFM *header*, which an all-`+infinity` surface satisfies.
   `local_zarr_render_carries_a_real_first_opacity_surface` states the contract and, since the
   fix, runs un-ignored in the default suite. Pre-existing — nothing in this run touched
   `palace-png`, the raycaster or `render_frame_attachments`.

   **Since fixed** — see item 1 of "Immediate next action". Neither of the two starting points
   suggested here was the cause; it was the `inout t` sentinel in `update_state`.

4. ~~§9.3.1 item 5 — operator migration (rechunk half).~~ **Done.** `PortableRechunkStream`
   splits a rechunk along the **slowest** axis into windows that each fit one page, so the existing
   fixed-binding kernel runs unchanged while the source it can serve grows past the ~1M-voxel cap.
   The slow axis is chosen so both runs stay contiguous; a fast-axis split would be strided and is
   refused rather than silently substituted. Fast-axis padding stays inside each window's memory
   extent; split-axis padding is reported as `padding_words` for the caller to zero-fill.

   **Watch the oracle.** The adapter test first compared against
   `PortableRechunkStream::rechunk_words`, which is derived from the very offsets under test — a
   mutation dropping `output_begin` from `input_offset` failed the core fixtures but *passed* the
   adapter one. The reference is now built from the layout definition inline and is mutation-checked
   against two perturbations.

   `resample_transform` remains deliberately un-redirected and the floor-nearest API explicit; a
   transform-compatible path still needs centre rounding, affine coordinates and border policy
   stated first.


### Consequences recorded, not resolved

Palace is now authoritative for all admissible scene frames on this host — volume blend,
annotation ordering, and which chunks are resident all differ from the native compositor. That is
intended per docs/plans/PLAN.md, but **no side-by-side visual comparison has been done**, and it is worth
doing before calling the route finished.

### Run adapter suites serially

`palace-wgpu-spike -- --include-ignored` passes **24/24 in 7.5 s** with `--test-threads=1`, but
does not finish at the default parallelism — it sat for fourteen minutes at ~100% CPU with no
test completing. Every test also passes individually in under a second, so this is concurrent
WGPU adapter/device acquisition on this host, not a slow test. Always pass `--test-threads=1` for
adapter suites. Diagnosing that deadlock is open work; it predates this milestone.

## Goal

Connect the portable raycaster to normal Palace level/chunk planning and physical camera rays;
support ordered multi-channel/layer DVR composition; use renderer-owned depth for annotations.

## Current state

The worktree is intentionally dirty. Preserve unrelated changes. `palace-dev/` is an untracked
nested Palace working tree whose changes are part of this work.

Implemented foundations:

- `palace-core::gpu` has bounded owner-tagged pages, trusted unit physical rays, paired RGBA plus
  first-opacity attachments, single-volume DVR CPU/WGPU paths, and `PortableDvrSceneFrameInput`.
- `PortableDvrSceneFrameInput` supports at most four globally non-aliasing pages, ordered layers
  and channels, per-channel transfer functions, physical AABB sampling, and a CPU source-over /
  Beer-Lambert oracle.
- `PortableDvrSceneGpuInput` serializes the admitted scene for a fixed-binding shader: pages and
  lengths, layer/channel records, transfer LUTs, rays, and step size.
- `palace-wgpu::WgpuOperatorRecorder::record_dvr_scene_frame` is a real fixed-binding WGPU
  compute pass with local-adapter parity against the core CPU oracle. `record_dvr_scene_frame_traced`
  exposes the shader's pixel-zero decode trace for adapters that have not been validated.
- Desktop direct single-channel camera DVR is routed through Palace page-DVR WGPU when admitted,
  with CPU fallback. Its picker reads Palace paired physical depth.
- Desktop scene admission now has `palace_dvr_scene_from_native_camera` in
  `crates/newvolim-desktop/src/main.rs`. It converts ordered admitted scene layers into the Palace
  scene contract, preserves world rays, physical transforms, global page owners, and transfer
  policy. Annotation-free scene rendering executes the Palace WGPU recorder and falls back to the
  core CPU oracle only when adapter acquisition or recording fails; unsupported/annotation packets
  retain the existing native scene renderer fallback.

## Important limitations

1. The desktop scene route still uses `LocalSession::local_layer_chunk_plan` with a
   webview-supplied chunk region, not normal Palace scheduler/level/chunk planning, and the
   portable route has no camera-driven level selection. This is the open half of §9.3.1 item 4.
2. The scene adapter clips hitting rays to the broad admitted-scene AABB. It is safe and bounded
   but can spend steps in empty space between disjoint layers; a later shader can use per-layer
   bounds. A ray that misses entirely is admitted as a degenerate transparent interval and is not
   a limitation.
3. Scene DVR and annotation-composite parity are proven on this Linux adapter only. Apple Silicon
   and Windows/D3D12 remain deferred acceptance gates; the scene shader trace exists so those runs
   are diagnosable.
4. The portable route has had no side-by-side visual comparison against the native compositor,
   whose volume blend and annotation-ordering rules both differ.

## Current annotation work (2026-09-21)

The web viewer now has editable QuPath annotations in the XY pane and projected
annotations in the 3D pane. The model and GeoJSON codec were ported from
`omezarr_viewers-rs`; the server keeps dataset-scoped layers in memory and
saves them explicitly under `annotations/<layer>/annotations.geojson`. ROI CSV,
JSON, Parquet and AnnData v1 tables can be imported; CSV ROI boxes can be
exported. See `docs/audits/STAGE0.md` under “Editable annotations” for behavior and tests.
The source parity follow-up adds target-aware Save, per-layer view settings,
hierarchy list, 3D Z spans and one-basis projection. The page and server release
builds are running together on `0.0.0.0:9876`; a live point round trip and a
browser layer-switch check passed.
The XY SVG overlay initially emitted literal `attr:d`/`attr:viewBox` names and
was invisible; direct SVG attributes fixed it. Headless Chromium on the live
release page now finds real paths for a temporary cell and its nucleus, with
real `d`, `stroke`, and `viewBox` attributes. The temporary layer was removed.
The browser bundle in `dist` is rebuilt and the existing release server on
`0.0.0.0:9876` serves it. The current 3D annotation compositor admits at most
4,096 projected primitives per frame; that is an existing Palace packet limit
for large imported layers.

## Completed milestone: Palace WGPU ordered-scene DVR

`WgpuOperatorRecorder::record_dvr_scene_frame` is a real WGPU compute pass driven solely by
`PortableDvrSceneFrameInput::to_gpu_input()`. It binds four static scalar pages, one combined
scene-metadata/transfer-LUT buffer, the trusted ray buffer, the paired RGBA/depth output, a
uniform, and the diagnostic trace. It matches `render_cpu` exactly on:

- nearest physical sampling inside half-open channel AABBs;
- declared channel order then declared layer order using premultiplied source-over;
- Beer-Lambert alpha correction `1 - (1 - alpha)^(step_size * 256)`, including the exactly-zero
  base that `pow` leaves undefined;
- first positive scene-sample opacity as physical ray distance;
- `+infinity` depth for transparent rays;
- stop at 0.95 opacity.

Scene layer/channel records and transfer LUT words share one storage buffer with a two-word
header (`layer_record_word_count`, `transfer_lut_word_offset`). That layout is now parity-proven,
but it remains an implementation choice rather than a frozen contract.

## Planning migration after scene parity

The normal Palace viewers are Vulkan feedback-table pipelines:

- `palace-dev/palace-core/src/operators/sliceviewer/mod.rs`
- `palace-dev/palace-core/src/operators/imageviewer/mod.rs`

Their request/use-table scheduling stage is the actual normal level/chunk planning seam. Do not
claim that replacing `LocalSession::local_layer_chunk_plan` alone completes this requirement.

## Evidence already run

- `cargo check --offline --manifest-path crates/newvolim-desktop/Cargo.toml` passes (only two
  existing unused slice helper warnings).
- `cargo check --offline --manifest-path palace-dev/Cargo.toml -p palace-wgpu -p
  palace-wgpu-spike` passes (one pre-existing unused-import warning in the spike).
- `cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-core --lib gpu::tests --
  --test-threads=1` passes 34/34, and `--lib portable_ -- --test-threads=1` passes 45/45.
- `cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-wgpu --
  --include-ignored --test-threads=1` passes 16/16, including two demand-resident channels sharing
  one residency map, a scene frame that bootstraps from
  nothing resident, level selection driving the demand loop through the scene pass, the GPU-driven
  demand loop,
  demand-resident scene parity against the static-page render, the ordered-scene parity, the mixed
  hit/miss frame, annotation-composite parity across every record kind, page-table lookup parity
  across probe chains, request-emission parity for key set, slot agreement, dedup and lossiness,
  and demand-resident scalar resolution per voxel.
- `cargo test --offline --manifest-path palace-dev/Cargo.toml -p palace-wgpu-spike --
  --include-ignored --test-threads=1` passes 24/24 in 7.5 s (it hangs without `--test-threads=1`).
- `cargo test --offline --manifest-path crates/newvolim-desktop/Cargo.toml --
  --include-ignored --test-threads=1` passes 53/53 in 29.0 s, and
  `-p palace-frame -- --test-threads=1` passes 10/10.
- `git diff --check` and `git -C palace-dev diff --check` passed before this handover addition.

Avoid claiming full `palace-core --lib` success: unrelated legacy Vulkan tests fail on this host
due to device initialization/validation failures. Targeted portable tests are the relevant local
evidence.

## Files to read first

- `docs/plans/PLAN.md`, section 9.3.1
- `palace-dev/palace-core/src/gpu.rs`
- `palace-dev/palace-wgpu/src/lib.rs`
- `crates/newvolim-desktop/src/main.rs`
- `crates/newvolim-wgpu-frame/src/main.rs` (`SCENE_SHADER`) as a behavioral reference only; do
  not copy its older ad-hoc blend semantics over the Palace CPU oracle.
## 2026-10-12 — orthogonal view parity

`docs/plans/ORTHOGONAL_VIEW_PARITY_PLAN.md` is implemented. `OrthogonalPlane`, `PlaneFrame`, and
`PerPlane<T>` are the shared coordinate/state contract. Progressive intensity and label tiles,
staged job previews, object queries, profiles, annotation tools, and supported SAM prompts now use
the same XY/XZ/YZ path. Side panes preserve anisotropic NGFF spacing. ROZT annotation schema 2
records the owning plane; other panes show read-only geometric cross-sections, while legacy and
QuPath files default to XY. Model revisions advertise their interactive planes and the server
validates them.

The release browser and server build successfully. The server is running on `0.0.0.0:9876` with
`--allow-root /husky/otherdataset/teresa --dataset-dir /husky/otherdataset/teresa`, state in
`/tmp/rozt-state`, and jobs in `/tmp/rozt-jobs`. Live XZ tile and profile requests against
`newvol-test-cells3d-anisotropic` returned HTTP 200.

## Future storage work: shard-aware reads

ROZT must eventually support efficient Zarr `sharding_indexed` access rather than requiring
re-encoding. S3/HTTP byte ranges can read an inner chunk without transferring its whole shard,
provided the reader caches the shard index and addresses the independently compressed inner
chunks. The intended design is one implementation across local files, HTTP, and S3: cache shard
indexes separately from compressed/decoded inner chunks, coalesce nearby range requests, and let
2D plane requests name source subregions rather than always materializing an outer logical chunk.
Palace's native Zarr path also needs codec support; today it rejects `sharding_indexed` even though
the portable `zarrs` path can decode it.

## 2026-10-25 — native progressive 2D chunks

The WebGL slice path now uses `/portable/source-chunks` (`RZC1`) instead of widening every source
sample to `u32`. The server preserves U8/U16/U32/F32, decodes independent chunks on a bounded
four-thread pool, and compression remains transport-only. The browser has a byte-budgeted native
LRU and uploads R8UI/R16UI/R32UI/R32F textures. A preferred pyramid level arrives in four-chunk
batches and is drawn after every batch over the reprojected last-complete level; latest-generation
checks prevent an obsolete batch from committing.

Live release measurements after restart: an Aftab uint16 chunk is 2,097,168 decoded bytes and
1,904,305 zstd wire bytes (legacy widened: 4,194,308 and 2,408,106); its first/warm requests took
84/45 ms. Four 2079_R4 uint8 chunks are 1,048,604 decoded bytes and 98 wire bytes (legacy widened:
4,194,320 and 183); first/warm requests took 47/20 ms, versus roughly 280 ms for the earlier cold
serial path. The focused `RZC1` test, WASM/server checks, release server build, `trunk build
--release`, headless WebGL smoke load, public health check, and `git diff --check` pass. The release
server is running at `0.0.0.0:9876` via `scripts/serve-teresa.sh`.

## 2026-10-25 — catalog-wide rendering performance pass

The browser's WebGL planes now request an exact XY/XZ/YZ fragment from each intersecting source
chunk, rather than transferring a complete 3-D decoded chunk for one slice. Request and binary
contracts live in `newvolim-protocol` (`SourcePlaneChunksRequest`, `RZC1`) with strict camel-case
serde. Browser cache identity includes source revision, layer/level/channel/chunk, plane and exact
source cut; presentation identity separately includes LUT/label state. Readers and decoded chunks
are process-shared, while per-canvas GPU texture history is bounded to 128 MiB. Progressive loads
fetch four centre-first tiles for first paint, then up to 64 per refinement. The server uses eight
bounded decode workers, matching the serving profile.

`scripts/benchmark_catalog.py` opened all 946 catalog entries: 945 real arrays succeeded and the
only failure is the intentionally metadata-only `newvol-test/anisotropic.ome.zarr` fixture. The 945
arrays form 23 storage classes; one representative of every class passed full-workset XY/XZ/YZ
binary validation. On `nedal_data-ND_dTubulin_2_s1`, cold XZ/YZ worksets fell from about 2.3/2.6 s
to 0.47/0.44 s after bounded parallel decode; warm worksets are 0.34/0.33 s for 264/240 source
chunks. Ordinary warm fragments are generally 5–22 ms.

Raw label ID tiles use fastest zstd/gzip transport and cached array readers. Segment-map identity
resolution is batched under one refreshed map snapshot: the Devendra supervoxel tile fell from
about 13.8 s warm to 70–82 ms. The same batching applies to `all` 3-D label volumes. Its first
bounded Devendra surface preview now takes 3.6 s (3.4 s one-time mask construction) instead of
timing out beyond 180 s; the next rotating preview is 17 ms and the final frame is 457 ms including
three hidden refinements. Ordinary 2079 raw label tiles are ~4 ms source time warm and compress a
2.1 MB decoded tile to ~19 KB on the wire.

The session registry is now a 256-entry LRU instead of failing permanently after the 256th opened
dataset; decoded pixels/readers remain in their independent bounded caches. A successful recursive
scan atomically writes `/tmp/rozt-state/catalog-snapshot.json`; subsequent restarts expose all 946
authorized paths on the first catalog response (~1.7 s here) while the authoritative rescan runs
in the background. Source and label routes emit `Server-Timing` phase data. The current release
server is public at `0.0.0.0:9876` via `scripts/serve-teresa.sh`.

Object/measurement discovery and 3-D overlay retention are bounded as well: the process keeps an
LRU working set of eight parsed feature datasets and eight built marker/mask sets, plus 128 opened
label arrays. In-flight requests own `Arc` snapshots, so eviction cannot invalidate their work.
Cold discovery is single-flight per dataset; four simultaneous requests for the 1.36-million-row
`2079_merged_registered` feature set all completed together in about 2.9 s instead of parsing four
copies. Ordinary 2-D object overlays no longer serialize every measurement column for every point;
values are opt-in while gate highlighting needs them, and the route uses fastest zstd/gzip. A
98,106-point YOLO viewport consequently fell from 20.98 MB of JSON to 1.64 MB on the wire and
about 140 ms end to end. The full values response remains available and measured 5.32 MB compressed.
The initial authoritative catalog walk also no longer clears feature entries loaded while that walk
is running: `2079_merged_registered` stayed warm across scan completion (manifest 72 ms and first
overlay 170 ms afterward), avoiding the previous apparent refetch shortly after server startup.
