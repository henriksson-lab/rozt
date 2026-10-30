# Pick and Paint Segmentation Corrections

Status: implemented, 2026-10-18

## Implementation result

- `blockflow-label-edit` owns continuous brush coverage, plane transforms, dirty-tile discovery,
  and dense conflict behavior. Blockflow SAM prompt/correction rasterization and ROZT use it.
- The Mask ribbon's **Paint** tool samples at pointer-down, freezes the target, supports a locked
  selected target and overwrite/protect policies, and previews the exact footprint on every plane.
- Fragment and supervoxel strokes collect stored fragment IDs and append one `ngff-label-map`
  assignment, so existing map undo/redo and cache generations remain authoritative.
- Dense labels use revisioned sparse level-zero overrides in the server state directory. Edits are
  composed into exact picking, all orthogonal pyramid tiles, and selected 3D mask volumes. Undo and
  redo restore whole drag transactions; the source OME-Zarr remains immutable.
- SAM has a sampled correction tool. It samples the exact composed RLE mask, freezes add/remove for
  the drag, and shares brush geometry with prompt masks and authoritative server correction.
- Dense keys include the timepoint. A stroke changes only the current frame. Existing SAM volume
  propagation remains an explicit action/job rather than an implicit brush side effect.

## Interaction contract

A brush drag is one transaction. Pointer-down samples the exact segmentation identity at the
level-zero voxel under the cursor and freezes that typed identity until pointer-up. Starting on
background freezes ID zero and therefore erases. A locked target lets a user extend one object
across background or disconnected areas without resampling it.

Display RGB is never an editing input. The browser obtains integer IDs from editable ID tiles or
the exact label-value endpoint. The server repeats the sample/identity check when committing an
unlocked stroke. A mismatch is a revision conflict, not a best-effort edit.

The brush is circular, uses a screen-pixel diameter in the UI, and records level-zero coordinates.
The same continuous-polyline rasterizer runs in the browser and server, so sparse pointer events
cannot leave gaps and preview pixels equal committed pixels. XY, XZ, and YZ use one axis mapping.

## Typed transaction

Each transaction carries:

- dataset, label layer, timepoint, plane, and fixed cut coordinate;
- the expected edit revision;
- the exact sample voxel and either `pickAtStart`, `background`, or a typed `EntityKey` target;
- a level-zero path and brush diameter;
- `overwrite` or `preserveExisting` conflict policy;
- an optional locked-target flag.

The response contains the new revision, resolved target, changed voxel or fragment count, and
level-zero dirty bounds and tiles. One accepted drag creates one append-only history record and one
undo step. Undo and redo are revision checked.

## Backends

The pointer controller, axis transform, continuous brush rasterizer, dirty-tile calculation, and
transaction UI are shared. Storage-specific adapters own their invariants:

1. **Direct SAM correction:** the target is binary. Starting in the composed final mask adds;
   starting outside removes. Add/remove update sparse include/exclude bitplanes. Reset correction
   remains an explicit operation because it restores the model proposal rather than a sampled ID.
2. **Dense integer labels:** covered level-zero voxels receive the frozen instance ID. Overwrite
   moves voxels from another object; preserve-existing only changes background or the target.
   Edits live in a revisioned sparse sidecar until an explicit materialization job writes a new
   OME-Zarr result. Original arrays remain immutable.
3. **Fragment or supervoxel layers:** rasterization collects exact stored fragment IDs. One
   transaction assigns the unique set to the frozen display segment through `ngff-label-map`.
   Voxel arrays are not rewritten.
4. **Time series:** sampling includes `t`. A detection target is resolved only at the current frame.
   A track target resolves to that frame's detection or returns a clear missing-member error.
   Temporal propagation is a separate explicit job and is never implied by a brush drag.

## Cache and rendering rules

The server stores edits by level-zero chunk/tile. A commit invalidates only intersecting label
tiles, derived outline tiles, selected-mask 3D data, and affected coarser pyramid tiles. Cache keys
include the exact edit or segment-map revision. Old and new generations are never combined in one
frame.

For dense sidecars, coarser rendering deterministically maps edited level-zero voxels into the
requested level. If multiple source IDs cover one coarse pixel, the most recent transaction wins;
materialization may later apply a configured label downsampler. Fragment edits instead change the
mapping revision and reuse the immutable fragment raster at every level.

## Shared code boundary

`blockflow-label-edit` in the Blockflow workspace is model and storage independent. It defines plane axes, brush coverage,
dirty tiles, and dense conflict behavior and is usable by the WASM client and server. Blockflow
jobs consume the same transaction semantics for materialization and propagation; model-specific
code remains in Blockflow. Protocol types convert to the small engine types rather than duplicating
geometry rules.

## Delivery order

1. Shared raster and typed wire contract with focused equality and conflict tests.
2. Fragment-map adapter and Mask ribbon brush, including lock target and immediate cursor/path.
3. SAM correction adapter using the shared raster.
4. Dense sparse-sidecar adapter, revision history, partial invalidation, and undo/redo.
5. Current-frame identity resolution and explicit Blockflow propagation/materialization jobs.
