# Fittings: arrangements and link sets

A **fitting** is one fitting / registration attempt and its current data, published to ROZT by an external
producer (for example the assembly manager) and shown in the viewer's **Fitting** ribbon. It holds:

- **members**: the image layers that take part, with role, group key and display name;
- **arrangements**: named sets of placements, one per member (the current best, alternatives, an overview layout,
  poses users saved);
- **link sets**: point-to-point links anchored to members (evidence, landmark pairs, matches, tracks), each with a
  score, a category / state, a short id and free metadata;
- a pointer to the **search** that produced it (a `search-status/1` source of the Searches page) and per-question
  pointers to the arrangements that show each alternative;
- free metadata and a revision number.

Nothing in ROZT is specific to one kind of fitting. ROZT draws, filters and styles links, applies arrangements and
saves user arrangements. It never judges evidence: rejecting a link or asking for a new match is done by the
producer (via its own decision channel or the Searches page's answer endpoint).

## Why one container

The schema lives in the small crate `crates/newvolim-fitting` (next to `newvolim-search-status`, no ROZT
dependencies), so a producer can depend on it by path. It is one document (`rozt.fitting/1`) with addressable
parts rather than separate top-level objects because:

- links and placements reference members; validating one document keeps every reference resolvable;
- one revision number covers a consistent state (a view can pin it; a writer can guard with `expectedRevision`);
- parts still have their own endpoints, so a producer can replace one link set and the viewer can add one
  arrangement without resending the rest;
- a producer's whole-document republish keeps the arrangements users saved (author `user`) that it does not
  mention, so a hand pose is never lost by a new search iteration.

The JSON Schema is committed as `crates/newvolim-fitting/schema/fitting-1.schema.json` (regenerate with
`UPDATE_FITTING_SCHEMA=1 cargo test --release -p newvolim-fitting`).

## Document

```json
{
  "schema": "rozt.fitting/1",
  "id": "asm-h2760-run42",
  "title": "Assembly run 42",
  "members": [
    {"id": "10a", "datasetId": "ds_5f0c…", "instanceId": "primary", "label": "10a", "role": "piece", "group": "disk 10", "order": 0},
    {"id": "10b", "datasetId": "ds_e7aa…", "label": "10b", "group": "disk 10", "order": 1}
  ],
  "arrangements": [
    {"id": "best", "label": "Best", "kind": "best", "score": 0.91,
     "placements": [{"member": "10b", "placement": {"rotationXyzw": [0, 0, 0, 1], "translationXyz": [120, -40, 0]}, "visible": true}]},
    {"id": "q7-b", "label": "Q7 alternative B", "kind": "alternative", "placements": [ … ]}
  ],
  "linkSets": [
    {"id": "evidence", "label": "Evidence", "frame": "physical", "scoreLabel": "p", "scoreRange": [0, 1],
     "categories": [{"id": "candidate", "color": [170, 170, 170], "dashed": true}, {"id": "rejected", "hidden": true}],
     "links": [
       {"id": "E17", "a": {"member": "10a", "point": [1200.0, 5310.5, 2400.0]}, "b": {"member": "10b", "point": [1180.0, 5290.0, 40.0]},
        "score": 0.62, "category": "confident", "label": "E17 10a-10b p=0.62", "metadata": {"op": "face-ncc"}}
     ]}
  ],
  "search": {"source": "h2760", "run": "run-42"},
  "questions": [{"question": "Q7", "arrangement": "q7-context",
                 "alternatives": [{"alternative": "A", "arrangement": "best"}, {"alternative": "B", "arrangement": "q7-b"}]}],
  "view": "sv_…",
  "metadata": {"runId": "run-42", "catalogKey": "…"}
}
```

| field | meaning |
|---|---|
| `members[].datasetId` | catalogue dataset ID of the layer's image (`GET /v1/datasets`, or a catalog name resolved by `GET /v1/datasets/{name}/channels`) |
| `members[].instanceId` | the image instance in a view that shows this member (`primary` = the view's reference image). The viewer resolves a member by `instanceId` when that instance is loaded, else by the first not yet used layer showing `datasetId` |
| `arrangements[].placements[].placement` | the same placement as a view's `imageInstances[].placement`: rigid, applied after the layer's own calibration, shared physical frame and unit |
| `arrangements[].author` | `producer` (default) or `user` |
| `linkSets[].frame` | `physical` (default): the layer's own NGFF physical coordinates x, y, z, voxel centre `i` at `translation + i * scale`, before its placement — the frame of `bspline_displacement_v1`; `voxel`: level-0 voxel indices x, y, z (centres at integers) |
| `links[].category` | free category / state; categories can carry a colour, `dashed` and `hidden` (hidden until shown) |
| `view` | a view to open the fitting in (shared-view token, `?sharedView=…` or URL); the Searches page links questions through it |

Limits: 4096 members, 1024 arrangements, 64 link sets, 200 000 links per set and 400 000 in all; IDs are 1–128 of
letters, digits, `-`, `_`, `.`, `:` (fitting IDs without `:`).

## HTTP API

| method and path | body | response |
|---|---|---|
| `GET /v1/fittings[?dataset=D&search=S]` | | `{"fittings": [summary…]}` (members' datasets, arrangement and link-set summaries, question links, view) |
| `GET /v1/fittings/{id}[?revision=N]` | | the fitting (newest, or one of the 32 newest revisions) |
| `PUT /v1/fittings/{id}[?expectedRevision=N]` | fitting | `{"id", "revision", "updatedAtMs"}`; 409 when the revision differs (`0` = must not exist) |
| `GET /v1/fittings/{id}/arrangements[?author=user]` | | `{"fitting", "revision", "arrangements": [...]}` |
| `PUT /v1/fittings/{id}/arrangements/{arrangement}[?expectedRevision=N]` | arrangement (its `id` may be omitted) | receipt |
| `DELETE /v1/fittings/{id}/arrangements/{arrangement}` | | receipt; 409 while a question points to it |
| `PUT /v1/fittings/{id}/link-sets/{set}[?expectedRevision=N]` | link set (its `id` may be omitted) | receipt |
| `DELETE /v1/fittings/{id}/link-sets/{set}` | | receipt |

Reads need the `Read` access class, writes `Write` (read-only accounts get 403). Request bodies of whole fittings
and link sets may be up to 128 MB. Every write validates the complete result, assigns the next revision and
replaces `<state-dir>/fittings/<id>/current.json` atomically; the 32 newest revisions stay in `revisions/`.

### Shared views

A view refers to fittings; it does not copy them. `ViewerSnapshot.fittings` (optional):

```json
"fittings": [{
  "id": "asm-h2760-run42",
  "revision": 7,
  "activeArrangement": "best",
  "linkSets": [{"id": "evidence", "visible": true, "hiddenCategories": ["candidate"]}],
  "style": {"colorBy": "score", "widthBy": "score", "width": 2.5, "minScore": 0.3, "show3d": true}
}]
```

- `revision` pins a revision (absent: the newest when the view is opened);
- `linkSets` empty: every set is shown; otherwise only the listed sets with `visible: true`;
  `hiddenCategories` / `shownCategories` override the document's category defaults;
- `colorBy`: `category` (default), `score`, `length`, `set`; `widthBy`: `none` (default), `score`, `length`;
- `showOverlays: false` (written only when off; the ribbon's "Show overlays") hides everything the fitting draws,
  in 2D and 3D, without changing `linkSets` or `style`; the overlays are then not built at all;
- `activeArrangement` only marks the arrangement in the ribbon; the placements are the view's own
  `imageInstances[].placement`. A producer that wants a view to open in an arrangement writes those placements
  into the view.

The image instances of the view must show the members (by `instanceId`, else `datasetId`).
`scripts/fitting/publish_fitting_demo.py` publishes a fitting and such a view.

### Links into a view

`/?sharedView=TOKEN&fitting=ID&arrangement=ARR` opens the view, attaches the fitting and applies the arrangement
once the view is ready (its images and placements restored and the fitting loaded). Encode the values as URL
query values (`:` as `%3A`; `.` needs no encoding); both forms are accepted.

### Rotated reference image

The panes, the camera and the slices of a view are expressed in the reference (`primary`) image's own frame. A
view whose reference has a rotating placement is therefore restored as the same scene with an unrotated
reference: every placement is composed with the inverse of the reference placement
(`ViewerSnapshot::with_unrotated_reference`, applied by the viewer and by `POST .../layers/restore`). Relative
poses, and so everything shown, are unchanged. Producers may write either form. The Searches page uses this for a question's alternatives when a fitting of that search
has `view` set and a `questions` entry for the question.

## Viewer

### Geometry

A link endpoint `p` of member `m` is drawn at

```text
world = placement_m( shown(p) + scale/2 )
```

where `shown(p)` is where the layer's B-spline field displays the tissue of `p` (the solution of
`x + D(x) = p`, as for knot handles; `p` itself without a field) and `placement_m` the layer's current rigid
placement. Links therefore follow their layers when a layer is moved, an arrangement is applied or a field is
edited, and a link's **length** (world distance of its endpoints, in the data's unit) is a live residual of the
current arrangement.

### Rendering

- **2D panes**: one instanced GPU overlay channel (`Links`) of the retained plane renderer, in pane voxel
  coordinates, so pan and zoom cost nothing. Each link is clipped to the pane's displayed slab
  (`[cut - before, cut + 1 + after)` along the normal, the pane slot's slab): a link inside the slab is drawn
  whole with dots at its ends; a crossing link is drawn over the part inside the slab with a diamond where it leaves.
  The scene is rebuilt when links, placements, the cut or the slab change.
- **3D view**: drawn by the renderer, through the path annotations use. The shown links are handed to the view's
  server session as an **on-top overlay** (`PUT /v1/datasets/{dataset}/display/top-overlay`, world segments with
  colour, width and end dots, at most 120 000; `TopOverlay` in `newvolim-protocol`). Every frame projects them with
  its own camera (`fitted_session_basis`, the projection of annotations and the ray caster) into Palace's projected
  annotation primitives at ray distance zero; the annotation composite pass, which runs after the volume, therefore
  draws them over the volume and over every annotation. The volume scene carries the overlay revision
  (`VolumeScene.topOverlayRevision`), so a changed overlay installs a new scene that captures the new session.
  This covers the native Palace route (and its progressive refinement), the portable routes and the browser WebGPU
  renderer (which composites the same server projection). Widths are given in CSS pixels of the 3D view
  (`referenceWidth`) and scaled to each frame's width, so interactive previews keep the line thickness.
  Picking in 3D projects the shown links' endpoints with the server's projection for the current view at click time.
- About 10 000 links per set: world endpoints are computed once per layer or document change; each pane rebuilds
  only its clipped primitive list; drawing is two instanced draw calls.

### Fitting ribbon

- **Fitting**: attach a fitting whose members show the open images (or detach / reload).
- **Arrangements**: one button for each main kind the producer wrote (`overview`, `best`, `partial`), then one
  button for all the others. It opens a searchable list over the panes, in columns: one group per question (the
  search's question title; its alternatives by score, with the question's part stripped from their labels), then
  "Saved and evaluated" (user arrangements and kinds containing `eval`, newest first), then the rest. The active
  arrangement is highlighted: a main button, or the list button showing its label. **Lay out…** arranges all
  images in rows by group (member groups, else the name without its trailing letters) or on a grid by name.
- **Save**: stores where the images are now as a new arrangement (`author: user`, id `user-<ms>`,
  `metadata.basedOn` = the active arrangement), in the frame of the active arrangement so the producer reads it
  in its own frame.
- **Links**: colour by and width by (dropdowns: category / score / length / link set; same for all / score / length),
  minimum score, line width, 3D on/off.
- **Details** (hidden until **Show details**): side-by-side columns over the ribbon width at one bounded height,
  each scrolling on its own: link sets and categories (show / hide); the selected link (short id with **Copy id**,
  set, category, score, current length in µm or mm, both ends as piece name plus rounded position, short readable
  metadata values, **Copy details** when values were left out, **Go to**); the shown links sorted by score or by
  length (longest first: the links the current placement fits worst); and the search questions with a button per
  alternative that applies its arrangement and a link to the Searches page.

When the ribbon changes height (a details panel, another tab, collapsing) a `ResizeObserver` on the ribbon runs the
same relayout as a splitter drag, so the 2D panes and the 3D view resize their render targets.

Applying an arrangement or a layout is one placement edit of all moved layers: one undo step, saved through the
placement endpoint like a gizmo move. The fixed reference image never moves: an arrangement is applied relative to
it (`P_i = R * A_ref^-1 * A_i`, with `A_ref` the arrangement's placement of the member the reference image shows
and `R` its current placement). Members that are not loaded are skipped and reported.

Links are picked by clicking in a 2D pane or the 3D view (within 6 pixels; the unified selection tries links
first). The selection is not part of a saved view.

## Tests

- `cargo test --release -p newvolim-fitting`: example document, dangling references, invalid values, committed schema.
- `cargo test --release -p newvolim-server --lib fitting`: publish, list filters, user arrangement saved and kept
  across a producer republish, retained revisions, `expectedRevision` conflicts, validation errors, deletion rules,
  persistence across a restart, read-only accounts refused.
- `cargo test --release -p newvolim-protocol --lib view`: `fittings` in a viewer snapshot round-trips and validates.
- `cargo test --release -p newvolim-ui --lib fitting_model`: member resolution, endpoints through placement and
  voxel frame, live length, styling and filters, slab clipping and picking, the 3D projection fit against a
  pinhole camera, arrangement composition round trip, grid layout.
- `cargo test --release -p newvolim-ui --lib question_links`: Searches page question → arrangement links.
