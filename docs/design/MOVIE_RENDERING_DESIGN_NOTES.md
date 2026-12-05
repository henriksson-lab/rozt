# Movie rendering in ROZT: research and design notes

**Status:** implemented first release, 2026-10-17. This file records the design, the delivered
system, and the boundaries of the first release.

## Implementation status

| Area | Status |
|---|---|
| Versioned project, snapshots, typed tracks, validation | Implemented |
| Pure deterministic evaluator and quaternion interpolation | Implemented |
| Durable per-user project storage and revision-checked API | Implemented |
| Sidebar and analysis-pane storyboard, thumbnails, reorder, capture, replace, duplicate, delete, scrub and preview | Implemented |
| Turntable, rocking, view, timepoint, XYZ slice, hold and round-trip templates | Implemented |
| Background MP4, WebM and PNG-sequence rendering job | Implemented |
| Frozen project and dataset revisions, manifest and poster | Implemented |
| Job progress, cancellation cleanup and atomic publication | Implemented |
| Artifact download from the Jobs page | Implemented |
| Preview synchronization for camera, time, channels, slices, layers and overlays | Implemented |
| Objects, measurements, tracks, gates, annotations and exported overlays | Implemented |
| Scale bar, time and title overlays | Implemented |
| Property-track creation and removal | Implemented |
| Label-volume compositing in final 3D output | Planned |
| Editable per-keyframe property values, camera paths, clipping and multi-pane output | Planned |
| SLURM frame rendering and resumable distributed ranges | Planned |

The first release deliberately targets a single 3D image pane. Label-layer state is captured and
revisioned, but the current volume renderer does not composite label volumes into final movie
frames. TIFF sequences and the ROZT frame bundle are reserved protocol values and are not offered
by the editor yet. Those boundaries are explicit so an export cannot silently claim content that
was not rendered.

## Goal

ROZT should let a user compose, preview, render, and retain publication and presentation quality
movies from an image dataset. A movie may animate the camera, time, slices, channels, rendering
settings, labels, objects, measurements, and annotations. Long renders must continue as background
jobs after the dataset or browser is closed.

The first interface should remain easy to understand: save interesting views as thumbnail
keyframes, arrange them in a storyboard, preview the result, then export it. Internally, the format
should use typed tracks so later versions can animate individual properties without replacing the
stored format.

## How established applications approach this

### Imaris

Imaris uses a keyframe animation workflow around the current scene. Historically, a keyframe can
capture more than the camera: it can include time, colors, object visibility, and orthoslicer state.
It also provides preset camera motions such as a full rotation. Recent versions add multiple saved
views and multiple named keyframe animations per dataset, and a scene-freeze feature for holding a
state during an animation.

The useful output design is WYSIWYG: the animation view adapts to the aspect ratio of the requested
video, so the composition visible while editing matches the rendered frame. Imaris exports H.264
and exposes the output dimensions before rendering.

Sources:

- [Imaris animation tutorial](https://imaris.oxinst.com/learning/view/article/imaris-animation)
- [Imaris 9.5 release notes: WYSIWYG animation size and H.264 output](https://imaris.oxinst.com/support/imaris-release-notes/9-5-0)
- [Imaris 10.2: improved keyframe animation and scene freeze](https://imaris.oxinst.com/versions/10-2)
- [Imaris 11.0: multiple views and animations](https://imaris.oxinst.com/support/imaris-release-notes/11-0-0)

**Lesson for ROZT:** users should be able to capture a complete, recognizable view rather than
having to build camera and display tracks separately. Movies should be named and stored with the
dataset. The editor must show the export crop and aspect ratio.

### Aivia

Aivia makes the captured state explicit. A keyframe stores the camera position, zoom, orientation,
and timepoint; per-channel visibility, rendering mode, color, and lookup table; object-set state;
and clipping or orthogonal plane state. Keyframes appear as thumbnails on a timeline.

Its animator supports adding and replacing keyframes, changing transition duration, previewing,
crossfading, watermarking, choosing common output sizes, and selecting frame rates from 20 to 60
FPS. The sequence is assembled by changing the live view and repeatedly capturing it.

Sources:

- [Aivia keyframe contents](https://aivia-software.atlassian.net/wiki/spaces/AW/pages/99287065/Keyframe)
- [Aivia Video Animator](https://aivia-software.atlassian.net/wiki/spaces/AW/pages/98599199)

**Lesson for ROZT:** a thumbnail storyboard is a good primary model, and a keyframe must capture
the whole scientific display state. Camera-only bookmarks would produce surprising movies when a
channel or object layer changes between shots.

### arivis Vision4D

Vision4D uses a Storyboard. The user adds the current 4D view as a keyframe and can also insert an
automatic sequence such as a 360 degree rotation. Interactive playback uses a faster rendering
mode, while final export uses the requested data and image resolution. Export settings include
MPEG-4, frame size, frame rate, timestamp styling, and a memory estimate.

Sources:

- [arivis Vision4D basics guide](https://bio.kuleuven.be/documents/lightsheet/arivis-vision4d-basics-guide.pdf)
- [ZEISS arivis Pro movie tutorial](https://knowledge.zeiss.com/rms/en/arivis-pro/tutorials/creating-movies)

**Lesson for ROZT:** preview and final rendering may deliberately use different quality levels,
but both must evaluate the same movie state at the same time. Templates remove substantial manual
work. Export should estimate cost before submission.

### Amira and Avizo

Amira and Avizo separate animation editing from output configuration. Their Animation Director
creates the animation, while the Movie Creation panel controls export parameters.

Source: [Thermo Fisher tutorial: creating a movie file](https://www.thermofisher.com/software-em-3d-vis/xtra-library/xtras/how-to-create-a-movie-file)

**Lesson for ROZT:** composition and encoding are separate concerns. A saved movie should not be
tied to one codec or resolution and should be renderable again with different output settings.

### ParaView

ParaView provides the most general model in this comparison. Its animation view contains tracks
for camera and arbitrary properties. Tracks contain keyframes with configurable interpolation.
Scene time can be a continuous sequence or snap to input timesteps, and data time may be coupled
to or controlled independently from scene time. Camera tracks can interpolate camera states,
follow a path, orbit an object, or follow changing data.

Preview runs as quickly as possible and may cache geometry. Export samples the timeline at the
chosen resolution and frame rate and can produce a movie or image sequence. The animation can also
be scripted in Python.

Source: [ParaView User Guide: Animation](https://docs.paraview.org/en/latest/UsersGuide/animation.html)

**Lesson for ROZT:** the durable internal representation should be tracks and typed values, even
if the initial UI primarily shows whole-scene keyframes. Movie time and dataset time must be
separate concepts.

### UCSF Chimera and ChimeraX

Chimera combines saved scenes, scripted commands, and frame recording. Its recorder distinguishes
capturing rendered frames from encoding them, supports supersampling and optional ray tracing, and
can run commands or scripts per frame. Molecular and microscopy examples animate clipping planes,
saved positions, labels, and 4D time series.

Sources:

- [UCSF Chimera Movie Recorder](https://www.cgl.ucsf.edu/chimera/1.3/docs/ContributedSoftware/movie/movie.html)
- [UCSF Chimera movie making](https://preview.cgl.ucsf.edu/chimera/data/downloads/1.7/docs/UsersGuide/movies.html)
- [UCSF 4D microscopy example](https://www.cgl.ucsf.edu/chimera/data/light-apr2017/light4d.html)

**Lesson for ROZT:** rendering frames and encoding a video should be distinct stages. Advanced
users will eventually benefit from reproducible declarative or command-driven animation, even if
the first release is graphical.

## Common design pattern

Across these systems, the recurring workflow is:

1. Arrange the current scientific view.
2. Capture it as a thumbnail keyframe.
3. Change the camera, time, slices, channels, or visible objects.
4. Capture another keyframe and set the transition duration.
5. Preview at interactive quality.
6. Render every output frame at deterministic final quality.
7. Encode the frames and retain enough metadata to reproduce the result.

The main difference is how much of the underlying track model is exposed. Imaris, Aivia, and
arivis lead with scene snapshots. ParaView exposes independent property tracks. ROZT should use a
snapshot-oriented editor backed by a track-capable format.

## ROZT experience

### Location and layout

Add **Movies** as a right-side dataset section and as an available analysis pane. The right-side
section lists saved movies and their latest render. Opening one places its editor in an analysis
pane. This keeps annotation tools in the ribbon and avoids crowding the top bar.

The editor contains:

- a preview using the normal ROZT renderer, with a visible export boundary;
- a horizontal thumbnail storyboard;
- **Add keyframe**, **Preview**, **Templates**, and **Render** actions;
- drag-to-reorder keyframes;
- per-keyframe **Replace**, **Duplicate**, and **Delete** actions;
- transition duration and easing between adjacent keyframes;
- a compact inspector for the selected keyframe or transition.

Multiple movies can be stored for one dataset. Creating a movie starts with the current view as
its first keyframe. A simple camera turntable should take only: **New movie**, **Turntable**,
**Render**.

### Initial templates

- 360 degree turntable around the current focus
- rocking rotation
- fly or zoom between two saved views
- timepoint sweep
- XY, XZ, or YZ slice sweep
- orbit around a selected annotation or object
- pause/hold and round trip

Templates generate ordinary editable tracks and keyframes. They do not need a second playback
engine.

### What a captured scene includes

A `SceneSnapshot` should contain stable, typed state needed to reconstruct the view:

- dataset identity and data revision;
- camera orientation quaternion, focus, zoom, projection, and viewport aspect ratio;
- dataset timepoint;
- channel visibility, color, window, opacity, inversion, and rendering mode;
- slice locations, depth scale, volume settings, and clipping planes;
- image layer visibility and transforms;
- label, object, measurement, tracking, and annotation layer visibility and styles;
- active gates and filters;
- scale bar, timestamp, titles, and other exported overlays.

Transient interface state such as hovered IDs, open menus, selection handles, and loading messages
should not be captured. The default output is the selected image pane rather than the whole ROZT
interface. Multi-pane export can be added later as an explicit composition type.

### Interpolation rules

Interpolation must depend on value type:

| State | Default interpolation |
|---|---|
| Camera orientation | shortest-path quaternion SLERP |
| Camera focus | linear, with optional smooth easing |
| Zoom | interpolate logarithmically |
| Numeric display settings | linear |
| Opacity | linear |
| Color | perceptual color interpolation |
| Dataset timepoint | snap to real timepoints |
| Layer visibility and categorical modes | hold, then switch |
| Gates, filters, and population definitions | hold, then switch |

Each segment supports **Smooth**, **Linear**, and **Hold**. Gate boundaries should not be morphed by
default because an intermediate gate can describe a scientifically unintended population.

## Storage model

Use a versioned, serializable `MovieProject` rather than storing an encoded movie as the source of
truth:

```text
MovieProject
  id, name, owner, schema_version
  dataset_id, dataset_revision
  duration
  scene_keyframes[]
  typed_tracks[]
  default_render_preset
  created_at, updated_at
```

Snapshots make editing easy. Typed tracks provide the durable evaluation model. A saved snapshot
can be expanded into track keyframes; storage may deduplicate unchanged values, but playback must
resolve each point to a complete state.

Store projects in ROZT's state database initially. Refer to datasets, layers, models, and object
tables by stable IDs and revisions. Do not write editor state into the OME-Zarr hierarchy until a
portable community convention exists. A rendered artifact should include a `movie.json` manifest
containing the resolved project revision, input revisions, renderer version, output settings, and
warnings.

Define the wire and persisted types in `newvolim-protocol`, using the same Rust types on both ends.
Apply explicit serde naming once at the type boundary and reject unknown fields. This avoids
hand-maintained camel-case request objects drifting between Rust and JavaScript.

## Rendering architecture

### Pure evaluator

Implement one deterministic evaluator:

```text
evaluate(movie_project, output_frame_index, output_settings) -> RenderState
```

The UI preview and background renderer must call the same evaluator. Interactive elapsed time must
never decide the scientific state of a frame.

### Background job

Final output should be a typed `movie.render` job in the existing job system. Its payload includes
the project ID and revision, dataset revision, output destination, dimensions, frame rate, codec,
quality, and overlay settings. The job can run locally first and later through the planned SLURM
executor without changing the project format.

The stages are:

1. validate and freeze input revisions;
2. evaluate and render each numbered frame;
3. encode the completed frames;
4. write the manifest and poster image;
5. atomically publish the output artifact.

Render into a temporary job directory. Cancellation removes temporary frames and incomplete
output. A final file is never visible under its destination name until encoding succeeds.

The encoder should receive arguments directly rather than through a shell. MP4/H.264 is the
compatibility default. WebM or newer codecs can be optional. An image sequence remains useful for
editing, archival workflows, and recovering a costly render. For local staging, raw RGBA blocks or
zstd-compressed frame buffers avoid spending substantial CPU time compressing PNG files before
the video is encoded.

The Jobs page reports validation, frame rendering, and encoding separately. It should show frames
completed, total frames, elapsed time, estimated time remaining, and a recent frame thumbnail.

### Preview and final quality

Preview may use a coarser pyramid level, reduced resolution, and the existing progressive renderer.
Final output must wait until every required image tile and overlay for frame N is ready before it
commits that frame. It must never capture a stale fallback image from frame N-1 or a partially
updated overlay.

Sequential frames usually have strong spatial coherence. The renderer can reuse the session chunk
cache, prefetch tiles needed by the next few frames, and retain GPU resources across frames. These
optimizations must be keyed by the complete evaluated `RenderState` and data revisions.

## Correctness requirements

- Camera rotation uses normalized quaternions and shortest-path SLERP, avoiding gimbal lock.
- Output dimensions and aspect ratio remain fixed for every frame.
- Frame count and timestamp sampling follow one documented endpoint convention.
- Data time snaps to available timepoints unless a future interpolation mode is explicitly chosen.
- Every rendered frame belongs to the frozen movie, dataset, layer, and renderer revisions.
- Missing or changed referenced layers fail validation by default instead of silently disappearing.
- Resume is allowed only when all input hashes and the renderer build match the interrupted job.
- Preview quality may differ from export quality; evaluated scene state may not.
- Export never records browser timing, loading placeholders, hover state, or progressive fallback
  frames.

## Suggested delivery order

### 1. Foundation

- protocol types for projects, snapshots, tracks, interpolation, and output presets;
- pure evaluator with quaternion camera interpolation;
- state database storage and project revisioning;
- manifest format and validation.

### 2. Useful first movie

- Movies list and storyboard editor;
- capture and replace complete scene snapshots;
- camera, focus, and zoom interpolation;
- turntable and hold templates;
- low-quality preview;
- local background render to MP4 and an image sequence;
- cancellation, cleanup, progress, and atomic output.

### 3. Scientific dimensions

- timepoint and orthogonal slice sweeps;
- channel and rendering-property tracks;
- labels, objects, measurements, gates, and annotation visibility;
- timestamps, scale bars, titles, and custom dimensions/frame rates.

### 4. Advanced composition

- explicit property-track editor;
- editable camera paths and target following;
- clipping plane animation;
- multi-pane compositions;
- SLURM execution and resumable distributed frame ranges;
- reusable movie templates and declarative command import/export.

## Decisions made by this proposal

- Use a storyboard as the default user model and typed tracks as the internal model.
- Store movie projects separately from rendered outputs.
- Keep movie time independent from dataset time.
- Render final movies as jobs on the server; do not record the interactive browser canvas.
- Capture the complete scientific scene state in a keyframe.
- Reuse ROZT's renderer and cache, with strict frame readiness and revision checks.
- Support multiple named movies per dataset.
- Begin with a single-pane movie and leave multi-pane layout animation for a later phase.

## Implementation decisions

- Movie artifacts stay in the owning job directory and are downloaded from the Jobs page. The
  normal job output target still records placement policy for future publication workflows.
- Changed image, annotation, or feature revisions invalidate a final render. The manifest freezes
  all resolved revisions and the renderer version; ROZT does not silently substitute newer data.
- FFmpeg is invoked directly for MP4/H.264 and WebM/VP9. PNG sequence is the first archival and
  editing format.
- Scale bars are computed from the evaluated camera and physical voxel calibration at the chosen
  output dimensions. Annotation and object geometry follows the render projection and output size.
- Output time is sampled at fixed rate over `[0, duration)`. Preview and final rendering use the
  shared typed evaluator, including the requested output frame rate.

## Current extension points

- Composite label volumes in the 3D final renderer, with captured palette, opacity, outlines and
  selected IDs.
- Let users edit individual values and times inside generated property tracks.
- Add target-following camera paths, clipping-plane tracks and multi-pane compositions.
- Add distributed frame ranges and strict resume matching when the SLURM backend is used.
- Implement TIFF sequence and a compressed ROZT frame bundle if those formats are needed in real
  archival workflows.
