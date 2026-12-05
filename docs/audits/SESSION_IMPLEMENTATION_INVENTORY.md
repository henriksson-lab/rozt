# Session implementation ownership inventory

Status: migration input for `docs/plans/PHYSICAL_MODULE_REORGANIZATION_PLAN.md`.

The 2026-11-02 inventory found 27 inherent `impl Session` blocks across 26 files,
containing 439 methods. Multiple inherent implementation blocks are not inherently wrong; the
defect is that feature, transport, and view modules can currently extend the global session API.
All retained inherent methods must move beneath `app/application/session/`.

## Canonical owners

| Owner | Responsibility | Existing sources |
|---|---|---|
| `session/mod.rs` | `Session` composition, construction, narrow store access, shell commands | `app/services/session.rs` |
| `session/requests.rs` | generations, resource ownership and stale-response admission | `services/session.rs`, `session_lifecycle.rs` |
| `session/lifecycle.rs` | connection, authentication, dataset/tab lifecycle and route restoration | `services/session.rs`, `session_lifecycle.rs`, `layer_loader.rs` |
| `session/navigation.rs` | focus, time, camera and pane coordination | `services/session.rs`, `session_render.rs` |
| `session/render.rs` | current-view render orchestration | `services/session_render.rs`, render methods in `services/session.rs` |
| `session/scene.rs` | snapshot/movie/scientific-scene coordination | `services/session_scene.rs` |
| `session/annotations.rs` | annotation, landmark, line-profile, placement and vessel orchestration | `features/annotations/{session,editors,instance_annotations,instance_overlays,placement,vessel_tracing}.rs` |
| `session/labels.rs` | label selection and proofreading orchestration | `features/labels/{selection,proofread}.rs` |
| `session/measurements.rs` | measurements, gates, object layers and label inspection | `features/measurements/session.rs` |
| `session/jobs.rs` | job submission/projection/current-workspace coordination | `features/jobs/session.rs` |
| `session/analysis.rs` | analysis-page coordination | `features/analysis/session.rs` |
| `session/movies.rs` | bookmarks, sharing, movies and keyframes | `features/movies/session.rs` |
| `session/plates.rs` | plate-page coordination | `features/plates/session.rs` |
| `session/sam.rs` | SAM work-area and preview coordination | `features/sam/{areas,preview,preview/sam_adapter}.rs` |
| `session/tracking.rs` | tracking-view coordination | `features/tracking/controller.rs` |
| `session/capabilities.rs` | typed feature availability and unavailable projections | replaces all feature-off Session stubs |

## Independently owned logic to extract

The migration must not merely move the current dependency bag. These owners have independent
state, lifetime, reuse, or headless-test value:

- `CatalogClient`, `AuthClient`, and `LayerLoader` beneath application services;
- resource pools/cache policy beneath their store owners;
- pure camera/navigation reducers;
- `VolumeStream`, `BrowserVolumeRenderer`, `FramePresenter`, overlay service,
  `SceneMutationController`, and typed render identities;
- a headless `SceneCoordinator`;
- `AnnotationClient`, `LandmarkController`, `LineProfileController`, and
  `VesselTracingController`;
- `LabelProofreadController`;
- `MeasurementClient`, `GateController`, `ObjectLayerController`, and
  `LabelInspectionController`;
- `JobClient` and `JobProjectionController`;
- `AnalysisController`, `MovieController`, `PlateController`, `SamController`, and
  `TrackingController`.

Session methods may remain as thin, useful orchestration entry points. Scientific reducers,
geometry, cache policy, serialization, retry/admission state machines, socket lifecycle, DOM event
decoding, and job-payload construction belong to the independent owners.

## Feature-off stubs to remove

There are 56 feature-off inherent no-op methods:

- analysis: 2 (`ui-page-analysis`);
- plates: 3 (`ui-page-plates`);
- SAM: 24 (`ui-ribbon-sam || ui-overlay-sam`);
- tracking: 27 (tracking/gating ribbon, pane, or overlay features).

Replace these with a composed `SessionCapabilities` value containing typed analysis, plates, SAM,
and tracking capability adapters. Unavailable variants return typed unavailable results or
projections. Feature modules must not define `impl Session`.

## Migration order and invariant

1. Move the Session definition, request authority, lifecycle, and navigation mechanically.
2. Compose capability adapters and remove feature-off inherent stubs.
3. Move every remaining inherent implementation beneath `app/application/session/` without
   changing behavior.
4. Enforce structurally that every inherent `impl Session` lives beneath that directory.
5. Extract render and scene owners, then measurements, annotations/labels/SAM, jobs, tracking,
   analysis, movies, and plates.
6. Replace backreferences with typed commands or narrow handles.
7. Add headless tests for reducers, identities, request admission, and retry behavior.

Initial regression baseline: the workspace scatter report must find 27 implementation blocks in
26 files. Final invariant: feature/view/transport/store modules contain zero inherent Session
implementations, and every retained implementation is beneath `app/application/session/`.
