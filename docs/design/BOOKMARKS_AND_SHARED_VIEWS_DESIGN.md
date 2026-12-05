# Bookmarks and shared views

## Purpose

ROZT should let a user:

1. save the current scientific view as a named bookmark;
2. return to that bookmark later;
3. create a link that another user can open;
4. apply a copy of the linked settings to their own viewer session; and
5. use the same captured scene in movie keyframes without maintaining two descriptions of a
   rendered view.

A shared link captures a view. It does not share a live browser session, cache contents, unfinished
pointer gestures, authentication, or job ownership.

## Findings in the current code

The movie implementation already contains most of the useful scientific scene contract.
`SceneSnapshot` stores:

- quaternion camera orientation, focus and 3D zoom;
- timepoint and slice positions;
- channel visibility, colour, intensity window, opacity and inversion;
- image, label, object and annotation layer visibility;
- object overlay requests;
- depth scale and export overlays.

The UI has one capture path, `current_movie_scene`, and one apply path, `apply_movie_scene`. The
server uses the same protocol type for thumbnails and final movie rendering. Movie projects also
record dataset and overlay revisions and deliberately refuse a final render when those inputs have
changed.

Several settings needed for a useful bookmark are currently outside `SceneSnapshot`:

- the active pane arrangement and split ratios;
- independent XY, XZ and YZ zooms;
- the separate 2D channel windows;
- label styles, identity colouring, selected identities and selected-mask 3D rendering;
- object display mode, colours, sizes, filters and gates;
- the open analysis pane and its durable input, such as a line profile or gate definition.

The current URL only identifies a dataset, workspace page, plate, or job. It does not encode view
state. This is useful: URLs can remain short and stable.

Blockflow has no display-state model, and its own design notes explicitly keep interactive viewer
state outside Blockflow operations. That boundary should remain. A Blockflow result can point to a
ROZT dataset and optionally to a ROZT shared-view ID; Blockflow should not parse or own the view
schema.

## Core decision

Extract a common, versioned **viewer snapshot** contract. A movie keyframe and a bookmark both use
its scientific scene section.

Do not make a bookmark a one-keyframe movie. Their policies differ:

| Concern | Bookmark or shared view | Movie render |
|---|---|---|
| Input changed | Apply compatible settings and report omissions | Refuse final rendering |
| Pane layout | Useful and saved | Excluded from single-pane output |
| Interpolation | None | Required between keyframes |
| Ownership | Personal bookmark; immutable shared copy | Mutable owned project |
| Recipient | Copies settings into a session | Evaluator produces frames |

The common structure should look like this conceptually:

```text
ViewerSnapshotV1
  scene: ScientificSceneV1
  workspace: WorkspaceViewV1?       # panes and split ratios
  analysis: AnalysisViewV1?         # gate/profile/lineage input

MovieSceneKeyframe
  id, at_seconds, easing_to_next
  scene: ScientificSceneV1

SavedView
  id, owner, name, revision
  dataset: DatasetRef
  snapshot: ViewerSnapshotV1
  created_at, updated_at

SharedView
  token, source_bookmark_id?
  frozen_snapshot: ViewerSnapshotV1
  dataset: DatasetRef
  created_by, created_at, revoked_at?
```

`ScientificSceneV1` should evolve from the current `SceneSnapshot`; movie evaluation and rendering
continue to use it directly. `ViewerSnapshotV1` adds interactive layout and analysis state around
that scene instead of putting GUI details into the movie renderer.

## What is captured

### Scientific scene

- primary and additional image dataset references;
- focus, crosshair, timepoint, camera quaternion, projection and 3D zoom;
- per-plane 2D zoom and slice position;
- channel state, including the separate 2D window where it differs from 3D;
- layer visibility, opacity and scientific display style;
- label identity colour domain, outline mode, selected IDs, isolate mode and selected-mask 3D mode;
- object colour, size, filter, display mode and selected object;
- gate definitions and their boolean combination;
- annotation layer visibility and style;
- depth scale and other renderer settings.

Selections are included only where they change the rendered result. Hovered IDs are not.

### Optional workspace state

- a semantic pane preset or pane tree using stable pane kinds such as `xy`, `volume`, `gate`, and
  `lineProfile`;
- split ratios;
- active ribbon tab only if restoring it materially helps continue the task.

The snapshot must not contain component IDs, DOM positions, CSS classes, or names of current GUI
controls. A future GUI can map the same semantic pane kinds to a different layout.

### Optional analysis input

- line profile plane and endpoints, with samples recomputed after opening;
- selected object table and gate axes plus the gate geometry;
- selected track or lineage identity when it is still present.

Responses, plotted samples, thumbnails, and loading flags are caches and are not saved.

### Explicitly excluded

- authentication, user identity and server connection credentials;
- jobs, job ownership and job submission forms;
- browser/server chunk caches and rendered tiles;
- in-flight requests, generations, errors and loading messages;
- open menus, hover state, pointer state, undo stacks and draft polygons;
- unsaved SAM prompts or brush strokes;
- annotation or segmentation data themselves.

Bookmarks reference durable annotations, labels and object tables. They do not duplicate that data.

## Stable references and compatibility

The present movie channel key is formatted from a dataset name and source index. It is adequate for
the current renderer but is weak for a view that may be reopened after channels are reordered. The
shared contract should use typed references:

```text
DatasetRef
  configured_id
  metadata_revision?       # advisory for shared views, mandatory for movie renders

ChannelRef
  dataset_id
  layer_key
  channel_name?
  source_index_fallback?

LayerRef
  kind
  stable_key               # NGFF path/table/layer identity, not a UI list position
  display_name?
  source_revision?
```

Apply channels by stable channel name when unique, then use the recorded source index as a fallback.
Apply label and table state by their persistent NGFF path or table identity. Numeric runtime layer
IDs remain internal and must not enter a shared view.

Use an explicit envelope:

```json
{
  "schema": "rozt.viewer-snapshot",
  "version": 1,
  "minimumReaderVersion": 1,
  "snapshot": {}
}
```

Compatibility policy:

- named typed fields with Serde are the only wire contract;
- new optional fields have defaults;
- a reader rejects an unsupported required version with a useful message;
- maintain migrations for the current version and one preceding version;
- do not promise indefinite migration of old bookmarks;
- a newer dataset revision is a warning for a bookmark and a hard error for a reproducible movie;
- missing layers, channels, objects, or panes are skipped and listed in an apply report;
- numeric values are validated and clamped to the opened dataset where appropriate.

This provides resilience to ordinary GUI refactors without preserving every historical UI model.

## Applying a view without partial or stale rendering

Applying a shared view should be one state transition rather than a sequence of UI callbacks:

```text
resolve link
  -> open dataset and load its layer/feature catalogs
  -> reconcile snapshot references against the loaded capabilities
  -> build ApplyPlan { resolved settings, warnings }
  -> commit all resolved signals in one batch
  -> advance tile/feature/volume generations once
  -> request the final visible panes
```

No render request should be issued while individual snapshot fields are being installed. The UI
shows `Opening shared view…` until the commit, then renders the final state. This avoids stale
requests temporarily restoring an earlier image or half of a bookmark.

The result should report, for example, `Applied 4 channels and 2 layers; object table “cells-v1” is
no longer present.` Warnings do not prevent the compatible part from opening.

## Bookmark and link semantics

### Personal bookmark

**Save view** captures the current snapshot under a name. Updating it uses an optimistic revision,
as movie projects already do. A compact **Bookmarks** section in the dataset sidebar lists saved
views with **Open**, **Update from current view**, **Share**, and **Delete** actions.

### Shared link

**Share** creates an immutable copy of the bookmark or current snapshot. The link contains only an
unguessable token, for example:

```text
https://server.example/view/sv_7J...Q
```

or, if routing constraints favour the existing page:

```text
https://server.example/?sharedView=sv_7J...Q
```

The full snapshot should not be placed in the URL. Snapshots can become large, URLs leak through
history and logs, and changing the schema would make inline payloads brittle.

Opening the link fetches the frozen snapshot and copies its compatible values into a new viewer
session. Subsequent edits by either person are independent. The recipient may choose **Save to my
bookmarks**. Updating the original bookmark never changes a link already sent; the owner can revoke
the link.

The token grants access to the saved settings only. Normal dataset authorization still applies. On
the current unauthenticated server this makes the link effectively public because the dataset is
already public.

## Blockflow integration

There are two useful handoffs, neither of which requires Blockflow to own display state:

1. A ROZT job result can expose **Open output** and optionally **Open output with view**. ROZT creates
   or resolves the shared view after the output dataset is published.
2. A standalone Blockflow run can emit a small result descriptor containing a dataset locator and
   an optional opaque ROZT shared-view URL. Blockflow treats that URL as an artifact link.

If “open Blockflow” means opening a Blockflow job from ROZT, the job page should retain its existing
job parameters and add the viewer link as an output action. Session settings still live in ROZT.
This follows Blockflow's existing boundary: computations produce datasets and metadata; the viewer
owns display choices.

## Storage and API

An initial implementation can follow `MovieStore`: one atomically replaced JSON document per saved
view beneath the ROZT state directory, loaded into an identity-scoped in-memory index. Shared tokens
need a second index. SQLite can replace this later without changing the protocol.

Suggested endpoints:

```text
GET    /v1/datasets/{dataset}/bookmarks
POST   /v1/datasets/{dataset}/bookmarks
GET    /v1/datasets/{dataset}/bookmarks/{id}
PUT    /v1/datasets/{dataset}/bookmarks/{id}
DELETE /v1/datasets/{dataset}/bookmarks/{id}
POST   /v1/datasets/{dataset}/bookmarks/{id}/shares
POST   /v1/datasets/{dataset}/shared-views       # share current unsaved view
GET    /v1/shared-views/{token}
DELETE /v1/shared-views/{token}                  # revoke, owner only
```

The public shared-view response contains the dataset reference and snapshot but no owner account
details beyond an optional display name.

## Reuse with movies

The implementation should refactor rather than copy the present movie code:

1. Rename or extract `ScientificSceneV1` from `SceneSnapshot` in `newvolim-protocol`.
2. Extract one UI `capture_scientific_scene()` method from `current_movie_scene()`.
3. Extract reconciliation and batched apply into `plan_scene_apply()` and `commit_scene_apply()`.
4. Have movie capture, bookmark capture and shared-view import call those functions.
5. Keep movie-only revision freezing, interpolation, overlays and render settings in the movie
   module.
6. Reuse the movie thumbnail renderer for 3D bookmark thumbnails after it accepts the common scene
   type. Add slice thumbnails separately because movie output currently renders a volume frame.

This also closes an existing movie gap: gates, detailed label styles and stable channel references
can be added once to the common scene and become available to both features.

## Delivery order

### 1. Shared contract and deterministic apply

- add the versioned snapshot, references, apply report and validation in `newvolim-protocol`;
- refactor movie capture to use the common scientific scene;
- implement capture, reconcile and one-shot commit in the UI;
- cover missing/reordered channels and missing layers with focused tests.

### 2. Personal bookmarks

- add durable identity-scoped storage and CRUD routes;
- add **Save view** and the compact sidebar list;
- restore a bookmark only after the dataset catalog is ready.

### 3. Sharing

- create immutable shared copies and unguessable revocable tokens;
- resolve `sharedView` during initial navigation;
- show the apply report and **Save to my bookmarks**;
- add **Copy link**.

### 4. Blockflow and jobs

- add an optional viewer-link artifact to published job results;
- let ROZT create a link targeted at a new output dataset;
- keep the snapshot opaque to Blockflow.

### 5. Extended state

- line profiles, gates, selections and tracking focus;
- bookmark thumbnails;
- optional portable export/import as a JSON file.

## Focused validation

Avoid a broad GUI test campaign. The useful checks are:

- Rust JSON round trip and v0-to-v1 migration fixture;
- a changed channel order resolves by name;
- a missing layer yields a warning and applies the remaining state;
- applying a snapshot emits one render generation, not one per field;
- movie capture and bookmark capture produce the same scientific scene;
- a revoked token cannot be fetched and a token never bypasses dataset access control.


## Pane slots, plane bookmarks and thick slabs (2026-11-26)

Three optional fields of `snapshot.workspace` (`WorkspaceView`) configure the 2×2 grid per slot
and carry a list of named plane positions. All are optional; an absent field keeps today's
behaviour, so older views and readers are unaffected. Scripts may write them directly into a
shared view (`view.snapshot.workspace`).

### `paneSlots`: per-slot content, center lock and slab

Slot indices of the 2×2 review grid: `0` top left, `1` bottom left, `2` top right, `3` bottom
right (defaults XY, XZ, YZ, 3D). A slot not listed keeps its default.

```json
"paneSlots": [
  { "slot": 0, "slab": { "slices": 31, "reduction": "max", "anchor": "before" } },
  { "slot": 2, "content": "xy", "cutOffset": 1,
    "slab": { "slices": 31, "reduction": "max", "anchor": "after" } },
  { "slot": 3, "content": "xz", "slab": { "slices": 9, "reduction": "mean" } }
]
```

| field | type | default | meaning |
|---|---|---|---|
| `slot` | 0..3 | required | grid slot |
| `content` | `"xy"`, `"xz"`, `"yz"`, `"volume"` | layout default | what the slot shows; only one slot shows 3D (an explicit `"volume"` wins; the default 3D slot then shows XY) |
| `lockCenter` | bool | `true` | follow the shared crosshair |
| `cutOffset` | int | `0` | when locked: plane = crosshair cut + offset, in slices of the reference image along the slot's normal |
| `cut` | uint | crosshair | when unlocked: the slot's own slice |
| `slab` | object | single plane | thick-slab projection (below) |

`slab`: `slices` (1..512 reference slices; 1 = ordinary plane), `reduction` (`"max"`, `"mean"`,
`"min"`), `anchor` (`"centered"`, `"before"` = the plane and the slices below it, `"after"` = the
plane and the slices above it). The server reduces the native source values per image layer
before display, so contrast windows apply to the projection.

### `planeBookmarks`: named plane positions

```json
"planeBookmarks": [
  { "name": "Level 412", "positionXyz": [null, null, 412], "plane": "xy",
    "slab": { "slices": 31, "reduction": "max", "anchor": "before" } },
  { "name": "Level 455", "positionXyz": [null, null, 455] }
]
```

| field | type | meaning |
|---|---|---|
| `name` | string | shown in the bookmark menus |
| `positionXyz` | `[x?, y?, z?]` | crosshair voxel indices of the reference image; `null` axes keep their position |
| `plane` | `"xy"`/`"xz"`/`"yz"`, optional | sets the chosen pane's content |
| `slab` | slab object, optional | sets the chosen pane's slab |
| `cutOffset` | int, optional | locks the chosen pane with this offset |

Choosing a bookmark (pane "…" menu, the View ribbon's active-pane group, or `[` / `]` for
previous/next) moves the crosshair and applies `plane`/`slab`/`cutOffset` to that pane only.
"Save bookmark" in a pane's "…" menu appends the pane's current plane, cut, slab and offset; it is
stored with the next saved or shared view.

### Transport

A slab pane's source tiles use the content-addressed GET route with an extra query parameter
`slab=<reduction>.<before>.<after>` in that layer's level voxels (e.g. `max.15.0`). The named
chunks are the ones containing the cut; the server reads their neighbours along the cut axis,
reduces, and replies in the plane format. The parameter is part of the ETag and of the browser
and in-memory cache keys. Occupancy culling covers every chunk the slab reaches. Deformed
(B-spline) and oblique-mapped layers still draw the single plane.

### `linkedCursor`: pointer position shared across panes

`"linkedCursor": true` (workspace field, omitted when false; toggle "Linked cursor" in the View
ribbon's Navigation group) marks the 3D point under the pointer in one 2D pane in every other 2D
pane. The point is the hovered pane's in-plane position at its displayed slice centre, in
reference voxels. Each other pane draws a full-width/height line pair and a ring at the point's
projection into its plane: solid when the point lies in that pane's displayed slice (or slab),
dashed when it lies off it. Two XY panes at different z (a locked offset pair) therefore show the
same x, y. The marker is DOM over the image, updated at most once per animation frame; it never
re-renders image data, and it disappears when the pointer leaves the panes.

The 3D pane draws no marker: its frames are rendered on the server (or by WebGPU) with a camera
the browser does not reproduce, so a point marker would need either a duplicated camera model
(easy to get subtly wrong) or a volume re-render per pointer move.


## Fittings in a view (2026-12-05)

`snapshot.fittings` (optional) attaches fittings (`rozt.fitting/1`, held by the server) with their link display
settings: `id`, optional `revision`, `activeArrangement`, `linkSets` (shown sets and category overrides) and
`style` (`colorBy`, `widthBy`, `width`, `minScore`, `show3d`). The view stores references, not copies. See
[FITTINGS_AND_LINK_SETS.md](FITTINGS_AND_LINK_SETS.md).
