# Painting labels on an image isosurface

The Labels ribbon provides **New layer** and **Paint 3D**. Select Isosurface for an image channel before painting. A new layer is an initially zero-valued label image on the reference image grid; creation writes only Zarr metadata into server state. Source image pixels and source labels remain immutable. Creation metadata records the server-admitted canonical source locator and creation revision in `rozt_authored_label.source_provenance`; copied NGFF transforms preserve the source frame. Exports should also record current source and label revisions. Later strokes use the existing sparse label-edit sidecars and revision history.

Choose **New object** for a new label ID, **Selected** to extend/correct the selected label, **Sample** to copy the ID underneath the start of the stroke, or **Erase** to paint background. After creating an object, subsequent strokes extend that object. Brush diameter is measured in screen pixels. Overlap policy is under **Parameters**. Alt-drag orbits and Shift-drag pans while Paint 3D is active. Undo and redo apply to the entire drag.

## Surface and coordinate semantics

Painting targets the visible reference-image isosurface, not an arbitrary depth slab or a sphere around a picked point. The server obtains depth and rays from the same isosurface rendering pipeline used for picking, with the submitted camera, image-channel isovalues, source revisions, and display recipe. Other visible image isosurfaces participate in depth occlusion. Voxels on the back wall or occluded by another image are excluded. The brush footprint is rasterized in screen space and admitted voxel support is checked against the visible depth.

The image's voxel calibration and scene placement are separate. Depth is converted through the shared physical-coordinate transforms into source voxel indices. Positive anisotropic scales, nonzero origins, and proper rotated/translated scene instances use the existing transform pipeline. `RigidPlacement` currently represents proper rotations only; a true reflected instance cannot be expressed by that API. Negative NGFF axis-scale import is a separate pre-existing renderer admission limitation. Layer creation preserves signed source transforms exactly and never silently replaces scales with their absolute values.

The client begins a stroke only after the displayed scene matches its current scientific presentation key. A stroke is discarded if the camera/source recipe, timepoint, selected label, or pane size changes while dragging. Server-side source revision checks and label revision compare-and-swap remain authoritative. Stale source grids and fragment-mapped layers are rejected.

## Limits

- Painting currently requires an image-channel isosurface on the reference image. Label-only isosurfaces are not targets.
- Up to four visible image-channel isosurfaces participate in occlusion.
- Depth supersampling is bounded at the shared sixteen-million-pixel render budget. If source voxels cannot be resolved safely, painting asks the user to zoom in rather than silently selecting coarse blocks.
- One drag is limited to 4096 path samples and 500000 changed candidate voxels; use shorter strokes when necessary.
- Generated label metadata and edit history live under the configured server state directory. Preserve that directory to retain authored annotations. The Teresa service uses persistent local `~/.local/state/rozt/teresa-review-state` (or `XDG_STATE_HOME`, overridable with `ROZT_STATE_DIR`); `/tmp/rozt-state` is a compatibility symlink. Cold validated backups are under `/husky/henriksson/for_imaging_ulf_stitch/rozt/deployment_backups/`.

## Implementation boundaries

Protocol and typed API contracts define creation and surface painting. Server dataset routes own scene/depth acquisition, the label feature store owns identity/revisions/persistence, and the UI controller owns transport admission. The transparent interaction overlay and compact ribbon controls do not introduce a second image renderer or copy image volumes.

Focused release tests cover front/back occlusion, another-image occlusion, anisotropic calibration and placement, grid mismatch rejection, persistent whole-drag undo/redo, collision-safe object IDs, and metadata-only authored layer discovery after store reload. Browser acceptance is recorded separately after exercising the complete creation/paint/render workflow.

The renderer still has a browser-host limitation above roughly 4.19 million pixels: the browser wire uses its existing scalar dispatch. The tested server picking recorder uses bounded two-dimensional dispatch. ROI-only picking through the same renderer is a followup optimization; ordinary display retains lazy GPU ray generation.
