# Multi-pane image view design

## Purpose

ROZT needs a navigable source-image pane in the cross-dataset Analysis workspace. The same
architecture must also allow several XY panes of one dataset in the regular viewer without losing
metadata, decoded tiles, browser chunks, or server-side chunk-cache reuse.

This document refines Stage 3 of `docs/plans/CROSS_DATASET_ANALYSIS_PLAN.md` and the pane work in
`docs/plans/ORTHOGONAL_VIEW_PARITY_PLAN.md`. The current Analysis source pane is a bounded server-rendered
PNG. It remains useful for galleries and thumbnails, but it is not the primary interactive image
view described here.

## Decisions

1. Build a small, generic `ImagePaneCore`. The Analysis source viewer and the full dataset viewer
   compose this core with different controls and layers.
2. Keep dataset resources and caches separate from mutable pane state.
3. Key runtime panes by `PaneId`. `PerPlane<T>` remains a coordinate helper and cannot own pane
   state because several panes may use the same plane.
4. Make coordination between panes explicit. Sharing a dataset never implicitly links navigation
   or display settings.
5. Keep tile requests immutable and complete: source revision and the full display recipe identity
   participate in every rendered-tile cache key.
6. Preserve the existing transactional tile-rendering invariants in
   `docs/design/TILE_RENDER_STATE_MACHINE.md`.

## Ownership model

```text
DatasetResourcePool
  DatasetResourceKey(dataset ID, source revision)
    immutable image descriptor
    pyramid and channel metadata
    shared rendered-tile cache
    shared in-flight tile requests
    shared decoded bitmap cache
    browser/WebGPU source-chunk residency where applicable

PaneRegistry
  PaneId
    DatasetResource binding
    ImageViewState
    TileFrameMachine
    optional CoordinationBindings
```

`DatasetResourcePool` is an LRU with a weighted memory budget. A pane holds a resource lease.
Releasing or closing a pane drops the lease; it does not immediately evict the resource. Existing
dataset-tab caching migrates into this pool instead of moving a single global cache between tabs.

`ImageViewState` is pane-local:

```rust
struct ImageViewState {
    plane: OrthogonalPlane,
    focus_xyz: [f64; 3],
    zoom: f64,
    cut: u32,
    timepoint: u32,
    display: ImageDisplayState,
}
```

The selected Analysis object updates the Analysis pane's binding, focus, cut and initial zoom. It
does not replace the regular viewer's active dataset or mutate another pane's viewport.

## Shared cache contract

A rendered tile is identified by a typed `TileKey` containing at least:

- dataset ID and source revision;
- image layer/source identity;
- orthogonal plane and cut;
- timepoint;
- pyramid level and tile coordinates;
- canonical display-recipe hash.

The display recipe covers enabled channels, stable channel identities, contrast windows, colors,
opacity and inversion. Two panes with equal keys share one in-flight request and one decoded bitmap.
Different recipes cannot collide. A changed source revision enters a new cache namespace.

The pane-local `TileFrameMachine` owns `desired`, `committed`, `epoch` and `pending`. Its decoded
lookups use the shared cache. This preserves correctness under out-of-order completion while
allowing several panes to reuse the actual pixels.

Cache layers are intentionally distinct:

1. HTTP/browser cache for immutable rendered tile responses.
2. Shared decoded bitmap cache to avoid repeated image decoding and duplicate requests in one
   browser session.
3. Browser renderer source-chunk residency when WebGPU rendering is used.
4. The existing server `SessionChunkCache`, shared by cloned dataset sessions.

Closing a pane or changing a layout must not clear these caches. Eviction is controlled only by the
pool budget and LRU policy.

## Components

### `ImagePaneCore`

The core consumes an explicit dataset resource and pane state. It does not read the global
`Session`. It provides:

- progressive intensity tiles;
- panning and wheel zoom;
- slice navigation;
- pyramid-level selection based on pane resolution;
- retained committed frames during replacement;
- scale bar, plane/cut position and loading/error state.

Shared helpers extracted from the current `OrthoPane` include plane geometry, world/screen
transforms, visible bounds, tile planning, tile placement, level selection and the tile transaction
state machine.

### Full dataset pane

The regular viewer composes `ImagePaneCore` with optional label tiles, object canvas, annotations,
SAM, selection, profiles, tracking, crosshairs and editing dispatch. Existing tools remain outside
the core.

### Analysis source pane

The Analysis workspace composes `ImagePaneCore` with:

- a compact channel editor for every channel;
- Z decrement, slider and increment controls;
- a `Fit object` action;
- source dataset and object identity;
- stale-source and loading status;
- `Open dataset`.

It has no editing tools or overlays initially. The static object-crop endpoint remains available to
the multi-selection gallery.

Channel presentation widgets become callback/controller driven instead of reading the global
`Session`, allowing both the sidebar and Analysis pane to reuse the same color picker, compact
contrast range, visibility, inversion and opacity controls.

## Pane coordination

Optional typed coordination scopes can link any subset of:

- in-plane focus;
- zoom;
- cut position;
- timepoint;
- crosshair;
- display recipe.

The standard XY/XZ/YZ review preset links the appropriate spatial coordinates. Multiple XY panes
can instead show independent Z slices, different channel recipes, an overview and detail view, or
different timepoints. No state is linked merely because panes share a `DatasetResource`.

## Server and protocol changes

Add an immutable dataset image descriptor response containing source revision, level-zero shape,
spacing and units, pyramid shapes, timepoint count, image layers and stable channel descriptors.
An image pane can then initialize without opening the full frame socket.

Plane tile rendering must stop depending on mutable server channel state. A request carries either
the canonical display recipe or a content-addressed recipe reference. Tile URLs contain the source
revision and recipe hash and remain immutable. The server validates that a requested source
revision is current before rendering.

Object-local automatic contrast is evaluated once when an Analysis selection is focused and sets
per-channel windows in `ImageViewState`. Panning does not continuously recompute contrast.

## Selection and opening flow

1. The embedding selects an `ObjectRef` and resolved locator.
2. The resource pool obtains or reuses the `(dataset, source revision)` resource.
3. The Analysis pane applies the collection/dataset/default display recipe.
4. It focuses the padded object bounds and chooses the centroid Z cut.
5. Shared cached tiles commit immediately; missing tiles load transactionally.
6. Manual pan, zoom, Z and channel changes remain local to the pane.
7. `Fit object` reapplies the locator focus without resetting channel choices.
8. `Open dataset` opens the full viewer with a copy of the current `ImageViewState`, bound to the
   same resource pool. Subsequent navigation is independent unless explicitly coordinated.

## Implementation sequence

1. Add `PaneId`, `DatasetResourceKey`, image descriptor, display state, immutable recipe hashing and
   typed tile keys.
2. Add the shared resource pool, in-flight request deduplication and decoded bitmap LRU.
3. Extract pure plane geometry, level selection and tile planning from `OrthoPane`.
4. Extract the pane-local transactional tile state machine and make the existing intensity layer
   consume the shared cache without changing full-viewer behavior.
5. Make plane tile requests stateless and revision/recipe keyed.
6. Add `ImagePaneCore` and migrate the regular intensity pane onto it while retaining its existing
   overlay and tool composition.
7. Replace the Analysis source PNG with the reduced navigable pane, full channel controls and Z
   navigation. Retain PNG crops for the gallery.
8. Transfer the Analysis view state through `Open dataset`.
9. Replace unique-plane runtime ownership with `PaneId` where needed, then expose a multiple-XY
   layout without another rendering implementation.

Batch compatible changes and keep validation focused: compile the affected crates, build the
release UI/server, and use a small two-pane cache probe plus one Analysis object-flow check.

## Acceptance criteria

1. The Analysis source pane pans, zooms and moves through Z with progressive pyramid tiles.
2. Every source channel is available with the standard ROZT channel controls.
3. Selecting another object focuses its padded bounds without remounting the embedding pane.
4. Two identical XY panes issue at most one tile request and decode per immutable tile key.
5. Two panes can use different cuts or display recipes without state or cache-key collisions.
6. Closing a pane, changing layouts or switching tabs does not clear warm dataset resources.
7. `Open dataset` starts from the Analysis view and reuses warm resources while subsequent
   navigation remains independent.
8. Source revision changes cannot display cached pixels from the previous revision.
9. Existing label, object, annotation, SAM and tracking behavior remains composed around the same
   shared intensity core.

## Implemented 2026-10-19

- Added an immutable image descriptor and source-revision cache on the server.
- Made plane tile URLs carry the source revision and complete, camel-case display recipe. The
  server applies that recipe to a render-local session clone and rejects stale revisions.
- Added pane IDs and a bounded dataset resource pool. Identical pane URLs share browser request
  and decoded-image caching, while pool-owned readiness survives pane and tab teardown.
- Extracted the progressive intensity layer used by both the regular orthogonal panes and the
  reduced Analysis image pane. It retains a committed frame until the next semantic frame can be
  shown and only lets the current epoch commit.
- Replaced the Analysis source preview with a pannable, wheel-zoomable, Z-navigable XY pane with a
  scale bar, loading state, object fit, and controls for every channel. Static PNG crops remain in
  the multi-selection gallery.
- `Open dataset` transfers focus, zoom, cut, timepoint, channel states and 2D windows into the full
  viewer. The copied state is independent after opening and reuses the same dataset resource.
- The existing `PaneId` split-tree identity is now also used by the reduced pane, so another XY
  pane can be added without using `PerPlane<T>` as its runtime identity.
