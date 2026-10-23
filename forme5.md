# Landmark annotations and registration

**Status:** first single-image landmark delivery implemented; multi-image work remains planned  
**Date:** 2026-10-23

## First-delivery implementation

ROZT now has a dedicated Landmarks ribbon and sidebar layer card. Landmark layers and observations
use shared, strict Rust wire types; persist their layer kind, schema version, dataset and source
revision, canonical XY/XYZ coordinate system, exact fractional coordinate, stable landmark ID,
name and type; and retain a QuPath point only as a compatibility projection. The same exact typed
coordinate projects into XY, XZ, YZ and the physical 3D scene. Users can place, select, rename,
type, relocate and delete observations.

The 3D placement tool requires an explicit visible channel isosurface target. One immutable request
captures camera, frame extent, pixel, source layer/channel and isovalue; the server isolates that
target, uses the renderer's first-opacity depth and returns both exact physical and unrounded
level-zero voxel coordinates. Request generations keep delayed replies from changing a newer edit.

The multi-volume workspace, correspondence tables and registration/stitching execution described
below remain later deliveries and are intentionally absent from the current controls.

## Decision

Landmarks will be a first-class subsystem with its own **Landmarks ribbon**. A landmark observation
has an exact, typed spatial coordinate and optional descriptive metadata. It reuses annotation
infrastructure for rendering, selection, undo and compatibility export, but neither the existing
plane-based geometry nor a particular correspondence algorithm is its authority.

Landmark observations, correspondence evidence and registration/stitching topology are separate
objects:

- a landmark says what was observed in one image;
- a correspondence set says which observations are asserted or proposed to refer to the same
  structure;
- an algorithm input says which images participate, how they are related and how landmark names,
  types and explicit correspondences are to be interpreted.

Cross-image projects belong to a neutral workspace. They are not stored under an arbitrarily
chosen reference image. The model must support several volumes in the existing main viewer, with
per-volume metadata and transforms into a common workspace scene.

Fractional slice navigation may be added independently. It is useful for interpolated image
inspection, but it does not provide a sufficient landmark model by itself.

## Scope of the first delivery

The first delivery is **landmark placement and editing in one open image**. It includes:

- creating and naming landmark layers;
- placing exact landmarks in XY, XZ and YZ;
- placing landmarks by clicking a selected isosurface in the 3D view;
- selecting, renaming, typing, relocating and deleting landmarks;
- showing the same landmark consistently in every applicable 2D pane and in 3D;
- saving the landmark layer with stable IDs, source revision and an explicit coordinate system.

It deliberately does **not** include loading several images into one scene, matching landmarks,
editing correspondence tables, drawing cross-image lines or running registration jobs. Those are
later parts, and the first delivery must not expose disabled or provisional controls for them.

This boundary is architectural as well as a UI choice: placement produces reusable observations;
later correspondence and registration features consume those observations without changing their
coordinates or identities.

## Why the existing annotation model separates Z

ROZT's editable annotation model was based on QuPath GeoJSON and OME-XML conventions. A shape is
a two-dimensional geometry attached to a plane:

- X and Y are geometry coordinates.
- Z, T and C identify the plane.
- ROZT additionally records whether the shape belongs to XY, XZ or YZ.

This is appropriate for a polygon drawn on one acquired image plane and preserves QuPath round
trips. It is not a geometric requirement.

It is a poor authority for landmarks because:

- a landmark is naturally a two- or three-dimensional point;
- a surface intersection generally has fractional X, Y and Z coordinates;
- the existing plane index is an integer;
- the stored representation depends on whether the point was created in XY, XZ or YZ;
- registration needs coordinates in an explicitly identified physical coordinate system.

Changing the existing plane index from an integer to a floating-point value would not solve the
last two issues and would weaken compatibility for ordinary planar annotations.

## Data model

Critical fields must be typed. Arbitrary string metadata is suitable for optional properties,
but it must not be the contract for coordinates, identities or correspondences.

```rust
struct Landmark {
    /// Stable identity of this observation in one image.
    id: Uuid,

    /// Optional user-facing name. A project or algorithm may require uniqueness.
    name: Option<String>,

    /// Optional semantic type such as "vessel bifurcation". Equal types define candidates,
    /// not necessarily correspondences.
    landmark_type: Option<LandmarkTypeId>,

    /// Exact coordinate and its declared coordinate system.
    position: LandmarkPosition,

    description: Option<String>,
    confidence: Option<f64>,
    enabled: bool,

    properties: BTreeMap<String, ScalarValue>,
}

enum LandmarkPosition {
    D2 {
        coordinate_system: CoordinateSystemRef,
        xy: [f64; 2],
    },
    D3 {
        coordinate_system: CoordinateSystemRef,
        xyz: [f64; 3],
    },
}
```

The landmark does not contain an authoritative cross-image `correspondence_id`. Correspondences
are separate relations. This avoids editing several image stores transactionally whenever a match
is accepted or removed, and lets several algorithms form different correspondence hypotheses over
the same observations.

The authoritative position should normally be in the image's intrinsic physical coordinate
system. Level-zero voxel coordinates are derived for display. The wire and persisted forms must
identify axes, order, units and coordinate system rather than relying on an undocumented XYZ or
ZYX convention.

OME-Zarr 0.6 defines continuous coordinate systems, image transformations and scene
transformations between images. Its convention places the center of the origin voxel at
continuous coordinate zero. ROZT should use that convention for new landmarks.

## Relationship to annotations

A landmark layer is a specialized annotation layer:

```text
Annotation layer
└── kind: landmarks
    ├── landmark 1
    ├── landmark 2
    └── landmark 3
```

The annotation layer needs an explicit kind and schema version. ROZT must not infer that arbitrary
point annotations are landmarks merely because particular metadata keys happen to exist.

A typed semantic extension can connect the models:

```rust
enum AnnotationSemantic {
    Landmark(LandmarkData),
}
```

For a landmark, the typed spatial position is authoritative. A conventional `Geometry::Point`
and plane can be generated for QuPath export and older readers. That compatibility projection
must never be edited independently of the landmark position.

The existing infrastructure can then be reused for:

- layer visibility and styling;
- selection and deletion;
- undo and revision tracking;
- 2D and 3D point rendering;
- depth-tested composition with image volumes;
- annotation persistence and compatibility export.

The physical scene annotation type already supports exact floating-point 3D points. The current
loss happens in the editable QuPath representation, where the cut coordinate is an integer plane.

## Fractional coordinates and slice views

A 3D surface click may create a position such as:

```text
[132.41, 582.77, 17.36]
```

That value remains unchanged when shown in any pane. The slice panes derive their presentation:

- XY shows the point at its X and Y position and uses its Z distance for visibility.
- XZ shows X and Z and uses its Y distance for visibility.
- YZ shows Y and Z and uses its X distance for visibility.
- The 3D pane renders the exact physical point.

The viewer can display the nearest acquired plane while reporting the exact landmark coordinate.
If interpolated fractional slices are added later, selecting a landmark may move a pane to the
exact fractional cut. Landmark storage must not depend on that viewer feature.

```text
Typed landmark
    ├── exact fractional spatial coordinate
    ├── identity, name, type and optional properties
    └── generated annotation presentation
          ├── 2D marker in XY
          ├── 2D marker in XZ
          ├── 2D marker in YZ
          └── depth-tested 3D marker
```

## Multi-volume workspace scene

The future main viewer must be able to load several image volumes, their labels, landmarks and
metadata into one scientific scene. The current "Add layer" mechanism is not a sufficient model:
it adds another dataset to a session owned by one primary dataset, and its UI summary does not
retain an explicit dataset identity for every layer. A multi-volume scene must treat every loaded
image as a peer.

```rust
struct WorkspaceScene {
    id: WorkspaceId,
    revision: u64,
    instances: Vec<VolumeInstance>,
    landmark_projects: Vec<LandmarkProjectRef>,
    display: WorkspaceDisplayState,
}

struct VolumeInstance {
    instance_id: VolumeInstanceId,
    dataset_id: DatasetId,
    source_revision: SourceRevision,
    intrinsic_coordinate_system: CoordinateSystemRef,

    /// Scientific mapping when known or accepted.
    transform_to_workspace: Option<SpatialTransform>,

    /// Optional temporary layout used only to arrange unregistered images for inspection.
    presentation_transform: Option<SpatialTransform>,

    display_recipe: VolumeDisplayRecipe,
    metadata_revision: Option<String>,
}
```

`dataset_id` and `instance_id` are different. The same dataset may appear twice with different
transforms or time selections. Landmark references use the instance when the distinction matters.

Scientific transforms and presentation transforms must remain separate. Arranging unregistered
volumes side by side for inspection must not accidentally become registration evidence or an
exported scientific transform.

Landmarks remain in each volume's intrinsic coordinate system. Rendering transforms them into the
workspace coordinate system. The coordinates are therefore unchanged when a volume is moved,
registered or displayed in another workspace.

The scene owns one camera and can render all participating volumes in the existing 3D pane. Slice
panes may either show one selected instance or a registered composite. Per-volume cards in the
right sidebar expose source path, image metadata, transform status, visibility and channel recipe.
Dataset chunk caches remain keyed by source revision and are shared by every pane and instance
that reads that source.

Bookmarks, shared links and movie scenes should snapshot the same `WorkspaceScene` display model,
including instance transforms and correspondence-line visibility. They reference landmark and
source revisions rather than copying mutable landmark documents.

## Identity and pairing across images

Landmark storage must not prescribe how correspondence is solved. Four concepts remain distinct:

1. **Landmark ID** identifies one observation in one image.
2. **Name** is optional evidence such as `vein_branch_3`. An algorithm may treat it as a hard key,
   a seed, a display label or ignore it.
3. **Landmark type** identifies a candidate class such as `vessel bifurcation`. Two landmarks of
   the same type are candidates; they are not automatically the same anatomical point.
4. **Correspondence group** is a separate assertion or hypothesis that observations refer to the
   same structure.

Correspondence policy belongs to the algorithm invocation. Examples include:

- accept only explicit groups;
- match unique equal names exactly;
- use names as seeds and solve the remaining one-to-one assignment;
- form candidates by landmark type, then solve a full one-to-one assignment from geometry or
  descriptors;
- ignore stored groups and recompute every correspondence;
- use explicit matches as constraints while rejecting inconsistent ones.

ROZT records which policy and algorithm produced a hypothesis. It does not silently turn equal
types or names into accepted matches.

```rust
struct CorrespondenceHypothesis {
    id: CorrespondenceSetId,
    project_id: LandmarkProjectId,
    revision: u64,
    producer: CorrespondenceProducer,
    policy: CorrespondencePolicy,
    groups: Vec<CorrespondenceGroup>,
}

struct CorrespondenceGroup {
    id: Uuid,
    name: Option<String>,
    members: Vec<LandmarkRef>,
    status: MatchStatus, // proposed, accepted, rejected
    score: Option<f64>,
}

struct LandmarkRef {
    volume_instance: VolumeInstanceId,
    layer_id: LandmarkLayerId,
    landmark_id: Uuid,
}
```

Per-image landmark positions are stored beside each image. Cross-image projects, hypotheses and
accepted groups are stored in neutral ROZT workspace state and can be exported as a versioned JSON
document. They reference:

```text
workspace volume instance + landmark layer ID + landmark UUID
```

The server's SQLite state is suitable for the mutable project index and optimistic revisions. A
portable exported document carries stable dataset references and provenance. If all images later
belong to one OME-Zarr scene container, the project may also be published alongside that scene,
but no image is selected as its owner.

### N-image topology

An N-image stitch or registration needs an explicit image relationship graph. A flat list of
datasets is insufficient because the operation may be a chain, a mosaic adjacency graph, all
images against an anchor, or a global multiway solve.

```rust
struct ImageRelationGraph {
    participants: Vec<VolumeInstanceId>,
    relations: Vec<ImageRelation>,
}

struct ImageRelation {
    fixed: VolumeInstanceId,
    moving: VolumeInstanceId,
    correspondence_sets: Vec<CorrespondenceSetId>,
    transform_model: TransformModel,
    algorithm: AlgorithmSelection,
}
```

Pairwise algorithms consume graph edges. A global solver may consume the whole graph and
multi-member correspondence groups. Choosing an anchor for a solve does not make that image the
storage owner.

For a small number of loaded images, correspondence groups can be displayed as rows with one
column per image. This matrix becomes unwieldy for many images, so the scalable presentation is a
relation graph plus a group table showing member chips. Filtering the table to one relation gives
the familiar two-column moving/fixed workflow.

A submitted job contains a resolved immutable snapshot of participants, topology, landmark
coordinates, source revisions, landmark-layer revisions and correspondence-set revisions. Later
edits cannot silently change a queued or completed job.

## Placing landmarks in 2D

A click in XY, XZ or YZ is converted immediately to a point in the image's declared coordinate
system. The owning pane is an interaction detail, not persisted spatial meaning.

For a two-dimensional image, the landmark remains a typed 2D point. ROZT should not invent an
arbitrary Z coordinate merely to fit a 3D structure.

## Placing landmarks on a 3D isosurface

The renderer must own surface picking. Reconstructing the point approximately from browser camera
state risks mixing a click with a newer frame, a different camera or a different cached image.

Every completed 3D frame should have an opaque frame ID. Its pick state retains:

- pane dimensions;
- camera and target;
- source and display revisions;
- camera rays or the information needed to reconstruct them;
- renderer-owned ray distance;
- the hit layer and channel when available.

A pick request should reference the displayed frame:

```json
{
  "frameId": "opaque-frame-id",
  "pixel": [421, 218],
  "surface": {
    "layerId": 0,
    "channel": 1,
    "mode": "isosurface"
  }
}
```

The result contains both authoritative physical coordinates and derived voxel coordinates:

```json
{
  "frameId": "opaque-frame-id",
  "physicalXyz": [12.4, 81.7, 35.2],
  "voxelXyz": [25.3, 170.1, 7.8],
  "hit": {
    "kind": "isosurface",
    "layerId": 0,
    "channel": 1
  }
}
```

ROZT already computes renderer-owned ray distances. A single-pixel pick should be resolved where
that depth is produced instead of transferring a complete depth image to the browser.

If multiple isosurfaces or volume channels are visible, the landmark tool needs a target selector.
Picking a selected channel's isosurface is deterministic. Generic first-opacity depth may refer to
a direct-volume-rendering contribution in front of the intended surface.

Frame IDs should also follow ROZT's display-state rules: the pick references the frame actually
visible under the pointer, including while a newer frame is loading.

## User interface

- Add a dedicated **Landmarks ribbon**, separate from the general annotation ribbon.
- Keep landmark data cards in the right sidebar, following the rule that data and layers live on
  the right while interaction tools live at the top.
- The ribbon contains place, select, relocate and delete tools; active landmark layer and type;
  optional name for the next point; and the 3D surface target when relevant.
- General annotation controls such as polygon fill, dense-region and line width never appear in
  the Landmarks ribbon.
- The sidebar shows a compact landmark table with name, type, coordinates, enabled state and
  optional confidence.
- A 2D click creates a landmark at the clicked spatial position.
- A 3D click creates one at the selected isosurface intersection.
- Selecting a landmark centers linked views on it.
- Right-click actions include rename, change type, relocate and remove.
- Relocating in 3D uses another surface pick; free screen-space dragging is ambiguous.

The first implementation is deliberately single-image and contains no correspondence editor.
Future multi-image mode adds project, relation and correspondence controls to the same ribbon.
For a selected pair relation, incomplete rows support the BigWarp-style workflow: select a row and
click each image to fill or replace its observation. For N images, the relation graph and filtered
group table replace a permanently wide matrix.

### Optional correspondence lines in 3D

When multiple volumes are loaded and positioned in the workspace scene, the 3D menu and Landmarks
ribbon can enable correspondence lines. Endpoints are transformed from each volume's intrinsic
coordinates into the workspace coordinate system.

Lines reflect the selected image relation graph rather than connecting every member to an
invented central image:

- `None` draws no connections;
- `Selected relation` draws only the active fixed/moving relation;
- `Registration graph` draws accepted groups along configured graph edges;
- `Proposals` additionally draws proposed matches, visually distinct from accepted ones.

Accepted, proposed and rejected matches use different line styles or colors. Residual magnitude
may control a color map after a transform has been fitted. Lines should be depth-tested by default,
with an optional X-ray mode for inspection inside opaque volumes. A correspondence spanning more
than two images is drawn along the configured relation edges, avoiding an all-to-all tangle and
avoiding a fictitious center point.

## Registration interface

`imaging_ulf_stitch/src/landmarks.rs` currently handles automatically detected two-dimensional
structural keypoints. Manual 3D landmarks should use a separate shared document type rather than
being forced into those structures.

The registration input contains:

- participating volume-instance and dataset identifiers and revisions;
- an explicit image relationship graph or a declared global-solve mode;
- coordinate-system references and units;
- 2D or 3D physical positions;
- landmark IDs, names, types, enabled state and optional confidence;
- requested correspondence policies and any selected hypotheses;
- landmark-layer, project and correspondence-set revisions and provenance.

Validation happens before fitting:

- 2D rigid fitting needs at least two distinct pairs, with three or more preferred.
- 3D rigid fitting needs at least three non-collinear pairs.
- 3D affine fitting needs at least four non-coplanar pairs.
- Mixed dimensions, units or unresolved coordinate systems are refused.

The resulting registration can be represented as an OME-Zarr 0.6 scene transformation between
the physical coordinate systems of the participating images.

## Implementation sequence

### Part 1: single-image landmark placement

- Add typed landmark and landmark-layer protocol types. Do not add correspondence types or
  controls to the active UI.
- Add a landmark annotation-layer kind and revision.
- Persist typed landmark semantics alongside compatibility GeoJSON properties.
- Add the dedicated Landmarks ribbon and right-side landmark table.
- Add placement, selection, rename, type assignment, relocation and deletion in XY, XZ and YZ.
- Project exact positions into every orthogonal pane and into the existing 3D annotation renderer.
- Keep the image dataset ID, source revision and coordinate-system reference in every layer
  snapshot so later multi-image work does not require migrating anonymous coordinates.

This part is independently useful and is the next implementation target.

### Part 2: exact 3D surface placement

- Give completed volume frames opaque IDs.
- Retain bounded pick information for the visible frame.
- Add isosurface target selection and a one-pixel pick API.
- Create exact physical landmarks from successful hits.
- Keep the previous visible frame pickable until its replacement is presented.

Parts 1 and 2 complete landmark placement without requiring a multi-image viewer or registration
job.

### Part 3: peer multi-volume scenes

- Replace primary-dataset-owned added layers with `WorkspaceScene` and peer `VolumeInstance`
  records.
- Render multiple transformed volumes and their landmarks in the main 3D pane.
- Show per-volume metadata and display controls in the right sidebar.
- Reuse dataset/source-revision chunk caches across panes and instances.
- Extend bookmarks, shared views and movie scenes with volume instances and their transforms.

### Part 4: correspondence projects

- Add neutral landmark-project and correspondence-hypothesis storage with optimistic revisions.
- Add image relation graphs, type/name policies and explicit accepted or rejected groups.
- Add pair-filtered and scalable N-image correspondence views.
- Add optional depth-tested 3D connection lines.

### Part 5: registration and stitching jobs

- Resolve and validate a revision-pinned registration payload.
- Require explicit participants and relation topology for N-image jobs.
- Add adapters for `imaging_ulf_stitch` and Blockflow registration jobs.
- Publish resulting transforms with explicit coordinate-system provenance.

## External precedents

- OME-Zarr 0.6 coordinate systems and scene transformations:
  <https://ngff.openmicroscopy.org/specifications/0.6/index.html>
- Napari point coordinates and per-point features:
  <https://napari.org/stable/howtos/layers/points.html>
- 3D Slicer markup fiducials:
  <https://slicer.readthedocs.io/en/v4.11/user_guide/modules/markups.html>
- BigWarp landmark pairing workflow:
  <https://imagej.net/plugins/bigwarp>

