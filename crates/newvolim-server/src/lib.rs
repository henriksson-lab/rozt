// Frame service for authorized local datasets.
//
// This is intentionally bound to loopback by default and accepts only canonicalized paths below
// explicitly configured roots. Remote stores, credentials, and multi-tenant authorization are
// separate Stage-3/4 work; they must not be silently inferred from this local service.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

mod access_policy;
mod annotation_snapshot_store;
mod annotation_store;
mod auth_store;
mod batch_backend;

mod collection_store;
mod dataset_identity;
mod dataset_version_store;
mod feature_store;
mod image_group;
mod inspect_job;
pub mod job_definition_catalog;
mod job_review;
pub mod job_runner;
pub mod job_store;
mod model_catalog;
mod movie_job;
mod movie_store;
mod physical_object_store;
mod pyramid_job;
mod sam_mask_store;
mod sam_worker;

mod tracking;
mod upload_store;
mod vessel_tracing;
mod view_store;
use crate::catalog::index::CatalogIndex;
use annotation_snapshot_store::AnnotationSnapshotStore;
use annotation_store::{
    AnnotationLayer, AnnotationSaveReport, AnnotationStore, RoiSaveReport, RoiTableSummary,
};
use auth_store::{AuthStore, Identity};
use batch_backend::SlurmBackendConfig;
use collection_store::CollectionCatalog;
use dataset_version_store::DatasetVersionStore;
use feature_store::FeatureStore;
use job_store::{DatasetPublication, JobOutputRoot, JobStore, ModelJobConfig};
use model_catalog::{BaseModelRuntime, ModelCatalog};
use movie_store::MovieStore;
use newvolim_render::planner::{
    finish_composition, CompositionSemantic, ExecutedComposition, OverlayOwner, RenderBackend,
};
use sam_mask_store::SamMaskStore;
use sam_worker::{SamImage, SamWorker};
use upload_store::{UploadStore, UPLOAD_CHUNK_SIZE};
use view_store::ViewStore;

use axum::{
    body::Body,
    extract::{
        ws::{WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Extension, MatchedPath, Path as AxumPath, Query, State,
    },
    handler::Handler,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::Next,
    response::Response,
    routing::{delete, get, patch, post, put},
    Json, Router,
};

mod server_services;
use server_services::bounded_storage;
use server_services::current_view_scope;
use server_services::isolate_view_recipe;
pub(crate) use server_services::prepare_frozen_scientific_scene;
pub(crate) use server_services::published_scientific_revision;
use server_services::published_scientific_session;
pub(crate) use server_services::published_scientific_source_identity;
use server_services::scoped_blocking;

mod http;
use blockflow::sam::{apply_binary_mask_strokes, MaskRasterShape, Sam2Variant};
use bytes::Bytes;
use http::response::BinaryRouteResponse;
use newvolim_api_contracts::endpoints;
use newvolim_api_contracts::endpoints::{
    AnnotationDatasetSource, AnnotationImageInstance, AnnotationVisibility,
    InstanceAnnotationQuery, InstanceAnnotationSources,
};
use newvolim_io::LocalSourcePolicy;
#[cfg(test)]
use newvolim_portable::routes::portable_orthogonal_slice_pngs_for_view;
use newvolim_portable::{
    render_budget::is_unrenderable,
    routes::{
        composite_scene_overlays, demand_scene_plan_only, empty_scene_frame,
        execute_portable_render_plan, palace_annotation_primitives, planned_scene_route_frame,
        portable_plane_crop_rgba, portable_plane_line_profile, portable_pyramid_shapes_xyz,
        portable_xy_crop_rgba, rgba_over_black_rgb, scene_render_plan, source_chunk_plan_only,
        ChannelStateInput, ChannelStateInputExt, NativePortableDrawRequest, RouteRenderer,
    },
    session::{DatasetPixels, LayerChannelSummary, LocalSession, PortableRendererContext},
};
use newvolim_protocol::{
    decode_sam_mask_patch, encode_sam_preview_binary, encode_source_chunks_binary, AccessClass,
    AnnotationLayerCreateRequest, AnnotationSaveTarget, AnnotationSceneQuery, AnnotationSnapshot,
    AnnotationSnapshotCreate, AnnotationSnapshotSummary, AuthSession, BinaryVolumeFrame,
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest,
    CatalogDirectoryList, CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus,
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, ChannelEdit, CompatibilityIssue,
    CompatibleJobDefinition, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    CreateJobLaunchDraftRequest, DatasetCatalogMetadata, DatasetCompatibility, DatasetId,
    DatasetImageDescriptor, DatasetInputRef, DatasetKind, DatasetList, DatasetListEntry,
    DatasetLocator, DatasetRecord, DatasetVersion, FrameCacheTelemetry, FrameProgress,
    FrameRenderer, FrameRequest, FrameSocketControlReply, FrameSocketRequest as SocketRequest,
    FrameTimings, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest,
    ImageInstanceOrderEdit, ImageInstanceTransformEdit, ImageMetadataKeySummary,
    ImageMetadataPatchOperation, ImageMetadataPatchResult, ImageMetadataPatchStatus, JobBatchMode,
    JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityRequest,
    JobCompatibilityResult, JobDefinitionContractSummary, JobDefinitionId, JobDefinitionVersion,
    JobDetail, JobEventPage, JobInputContract, JobInputSelection, JobLabelPreviewSummary,
    JobLaunchDraft, JobLogSlice, JobOutputContract, JobOutputRootSummary, JobOutputTarget,
    JobRunProgress, JobSubmission, JobSummary, LabelTileQuery, LayerVisibility, LoginRequest,
    ModelAliasRequest, ModelArchiveRequest, ModelTrainingScope, MovieProject, MovieProjectCreate,
    MovieProjectSummary, MovieProjectUpdate, MovieRenderJobPayload, ObjectOverlayRequest,
    ObjectsQuery, OperationPolicy, OrthogonalPlane, PatchJobLaunchDraftRequest, PlateDetail,
    PlateField, PlateListEntry, PlateTrackingResult, PlateWell, RenderView,
    RequestedOutputPlacement, ResolvedDatasetBindings, SamAcceptMode, SamAcceptRequest,
    SamAcceptResponse, SamMaskCandidate, SamMaskMode, SamMaskSessionCreate, SamMaskSessionState,
    SamMaskShape, SamMaskStroke, SamPreviewRequest, SamPreviewResponse, SamPromptSet,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamPropagationStatus, SamRleMask, SamWorkArea, SamWorkAreaCreate, SamWorkAreaImageRecipe,
    SamWorkAreaPublishedResult, SamWorkAreaUpdate, SceneChunksRequest, ScenePlanParameters,
    ScenePlanRequest, SceneSettings, SegmentationModelRevision, SegmentationPromptCapability,
    SelectedLabel3dRequest, SourceChunkScalar, SourcePlaneChunksRequest, TileDisplayRecipe,
    TrainSamDecoderJobPayload, UploadCreateRequest, UploadSessionSummary, VolumeRenderIntent,
    MAX_SAM_MASK_PATCH_BYTES, SAM_MASK_PATCH_CONTENT_TYPE, SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
use newvolim_residency::points::MarkerSet;
use newvolim_scene::{qupath::Annotation as QuPathAnnotation, qupath_geojson, LayerId};
#[cfg(test)]
use palace_frame::render_local_zarr_orthogonal_at_png;
#[cfg(feature = "renderer-native")]
use palace_frame::render_local_zarr_with_camera_attachments;
use palace_frame::{CameraControls, FrameSize, PersistentRefineResult};
#[cfg(feature = "renderer-native")]
use palace_frame::{
    NativeMaskVolume, NativeProjectedMarker, PersistentFrameRenderer, PersistentRenderResult,
    ProgressiveFramePolicy, ScalarPlacement, ScalarRenderMode, ScalarTransfer,
    ScalarVolumeSelection, ScalarVolumeSource,
};
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot};
use tokio_util::io::ReaderStream;
use tower_http::{
    compression::{CompressionLayer, CompressionLevel},
    cors::CorsLayer,
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
};

/// Bounds a single unauthenticated loopback frame request before it reaches the renderer.
const MAX_FRAME_PIXELS: u64 = newvolim_protocol::MAX_VOLUME_FRAME_PIXELS;

static MOVIE_THUMBNAIL_RENDER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SCIENTIFIC_SESSION_STORE: OnceLock<SessionStore> = OnceLock::new();

mod cli;
use cli::{Args, AuthMode, Command, GuestCommand, JobBackendChoice, UserCommand};
mod bootstrap;
#[cfg(test)]
use bootstrap::app_router;
use bootstrap::default_slice_axis;
pub use bootstrap::run;

mod config;
use config::{CachedCheckpointDigest, CatalogSourceConfig, LiveCatalogSnapshot, RegistryConfig};

mod checkpoint_digest_cache;
use checkpoint_digest_cache::CheckpointDigestCache;

mod app_state;
use app_state::{AppState, PersistedCatalogSnapshot, PersistedDatasetIdentity};

mod filesystem_capability;

use catalog::coordinator::CatalogScanCoordinator;

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

mod session_store;
use session_store::SessionStore;

// A tab gets its own mutable recipe. Native readers/chunk caches remain shared.
tokio::task_local! { static REQUEST_VIEW_SCOPE: Option<newvolim_protocol::ViewSessionId>; }

use render::model::{
    FrameJob, InstalledVolumeScene, PortablePhaseTelemetry, PreparedScientificScene,
    RenderCacheTelemetry, RenderDispatchCommand, RenderedFrame, SessionId, VolumeImageCodec,
    VolumeRenderFrame, VolumeRenderWork, PALACE_REFINEMENT_IDLE,
};
#[cfg(feature = "renderer-native")]
use render::model::{
    PALACE_INTERACTIVE_BUDGET, PALACE_REFINEMENT_BUDGET, PALACE_SETTLED_BUDGET,
};

#[cfg(feature = "renderer-native")]
use crate::render::encoding::encode_palace_volume_transport;
use crate::render::encoding::encode_portable_volume_transport;
#[cfg(feature = "renderer-native")]
use crate::render::encoding::palace_native_markers;
#[cfg(feature = "renderer-native")]
use crate::render::encoding::palace_native_masks;
#[cfg(feature = "renderer-native")]
use crate::render::encoding::palace_native_scalar_request;

/// The volume frame for one request. With the dataset's portable session available this is
/// `scene_route_frame` — the same function the desktop displays and picks against, in its own
/// order of preference (demand-driven, static Palace scene, native recorder) — with the
/// session's annotations composited over a Palace frame. Without a session (a dataset that
/// cannot be opened as a portable layer, or a route error) it is Palace's Vulkan raycaster,
/// which is what every server frame was before.
fn render_volume_frame(
    session: Option<&LocalSession>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    markers: &MarkerSet,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
) -> Result<VolumeRenderFrame, String> {
    if let Some(session) = session {
        #[cfg(feature = "renderer-native")]
        let native_request = palace_native_scalar_request(session);
        #[cfg(feature = "renderer-native")]
        let native_available = palace_native.is_some() && native_request.is_some();
        #[cfg(not(feature = "renderer-native"))]
        let native_available = false;
        let render_plan = scene_render_plan(session, markers, wants_depth, true, native_available);
        let semantics = render_plan.intent;
        #[cfg(not(feature = "overlay-scientific"))]
        if semantics.projected_annotations
            || semantics.world_annotations
            || semantics.marker_points
            || semantics.marker_segments
            || semantics.mask_volumes
        {
            return Err(
                "scientific overlay compositor is not installed in this server build".into(),
            );
        }
        let request = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        // Every image layer hidden: overlays over an empty frame of the same camera geometry.
        if let Some(empty_plan) = render_plan.attempt(RenderBackend::EmptyScene) {
            let mut executed_composition = ExecutedComposition::default();
            let composition = empty_plan.composition_for(&executed_composition);
            let attachments = composite_scene_overlays(
                session,
                request,
                empty_scene_frame(request)?,
                markers,
                true,
                false,
            )?;
            finish_composition(&composition, &mut executed_composition)
                .map_err(|error| format!("empty-scene composition contract failed: {error:?}"))?;
            stage.release();
            let (png, pfm) =
                encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
            return Ok(VolumeRenderFrame {
                png,
                mime_type: image_codec.mime_type(),
                codec: image_codec,
                ray_distance_pfm: pfm,
                renderer: "portable-empty",
                native_timings: None,
                portable_gpu_ms: 0.0,
                attachment_ms: 0.0,
                overlay_ms: 0.0,
                encode_ms: 0.0,
                annotation_projection_ms: 0.0,
                cache: Default::default(),
                portable_phases: Default::default(),
            });
        }
        // Prefer Palace's mature native Vulkan runtime when it can represent the scene exactly.
        // The capability check is deliberately narrow. One to four scalar volumes with matched
        // source pyramids may carry independent proper-rigid placements and are integrated in one
        // Palace ray march; a lone scalar may instead be an isosurface. Unsupported geometry
        // stays on the portable ordered-scene renderer rather than silently losing a layer.
        // Keep embedded trace graphs on the native path. Palace composites their projected
        // ribbon triangles against the volume's first-opacity depth attachment on the GPU.
        // The portable renderer can integrate those triangles as ray events, but making that
        // exact translucent ordering the default turned every graph-bearing dataset into a
        // multi-second CPU preparation path even when the graph was modest.
        #[cfg(feature = "renderer-native")]
        let native_admitted = render_plan.attempt(RenderBackend::PalaceNativeScene);
        #[cfg(feature = "renderer-native")]
        if let (Some(service), Some((native_root, transfers)), Some(plan)) =
            (palace_native, native_request, native_admitted)
        {
            let annotation_projection_started = Instant::now();
            let annotations = palace_annotation_primitives(session, root, size, controls)?;
            let world_annotations = session.world_graph_annotations().cloned();
            let projected_on_gpu = !annotations.is_empty();
            let world_on_gpu = world_annotations.is_some();
            let annotation_projection_ms =
                annotation_projection_started.elapsed().as_secs_f64() * 1_000.0;
            let marker_camera =
                newvolim_portable::routes::session_marker_camera(session, controls)?;
            let mixed_depth_overlays = !markers.masks.is_empty()
                && (!markers.points.is_empty() || !markers.segments.is_empty());
            let native_masks = if mixed_depth_overlays {
                Vec::new()
            } else {
                palace_native_masks(markers).unwrap_or_default()
            };
            let masks_on_gpu = native_masks.len() == markers.masks.len();
            // Points and masks each stay on the GPU independently. Their mixed three-fragment
            // path remains on the exact CPU compositor until Palace and the CPU ray caster share
            // one deterministic depth-order key at near-coincident surfaces. Trails likewise
            // retain the CPU fallback for translucent overlap ordering.
            let native_markers = if markers.masks.is_empty() {
                palace_native_markers(markers, &marker_camera, size)
            } else {
                None
            };
            let points_on_gpu = native_markers.is_some();
            let native_markers = native_markers.unwrap_or_default();
            let overlay_camera = if native_masks.is_empty() && world_annotations.is_none() {
                None
            } else {
                Some(palace_frame::CameraRayBasis {
                    origin: marker_camera.origin,
                    forward: marker_camera.forward,
                    right: marker_camera.right,
                    up: marker_camera.up,
                    focal_scale: marker_camera.focal_scale,
                })
            };
            let markers_need_depth = !markers.segments.is_empty()
                || (!points_on_gpu && !markers.points.is_empty())
                || (!masks_on_gpu && !markers.masks.is_empty());
            let read_depth = markers_need_depth || wants_depth;
            let frame_duration = match render_intent {
                VolumeRenderIntent::Interactive => PALACE_INTERACTIVE_BUDGET,
                VolumeRenderIntent::Settled | VolumeRenderIntent::Final => PALACE_SETTLED_BUDGET,
            };
            let palace_worker_started = Instant::now();
            let native_result = service.render(
                &native_root,
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                native_masks,
                native_markers,
                overlay_camera,
                ProgressiveFramePolicy {
                    frame_duration,
                    read_depth,
                },
            );
            let palace_worker_ms = palace_worker_started.elapsed().as_secs_f64() * 1_000.0;
            match native_result {
                Ok(native) => {
                    let mut executed_composition = ExecutedComposition::default();
                    if projected_on_gpu {
                        executed_composition.consumed(
                            CompositionSemantic::ProjectedAnnotations,
                            OverlayOwner::Backend,
                        );
                    }
                    if world_on_gpu {
                        executed_composition
                            .consumed(CompositionSemantic::WorldAnnotations, OverlayOwner::Backend);
                    }
                    if points_on_gpu && semantics.marker_points {
                        executed_composition
                            .consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
                    }
                    if masks_on_gpu && semantics.mask_volumes {
                        executed_composition
                            .consumed(CompositionSemantic::MaskVolumes, OverlayOwner::Backend);
                    }
                    let composition = plan.composition_for(&executed_composition);
                    // Palace has returned CPU-resident attachments and its dedicated Vulkan
                    // worker is free. Permit the next camera now; overlays and encoding below
                    // run concurrently on this blocking worker.
                    stage.release();
                    let native_timings = native.timings;
                    let renderer = if native.is_final() {
                        "palace-vulkan-final"
                    } else {
                        "palace-vulkan-preview"
                    };
                    let attachment_started = Instant::now();
                    if let Some(native) = native.attachments.portable_frame_attachments() {
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let overlay_started = Instant::now();
                        let mut cpu_markers = markers.clone();
                        if masks_on_gpu {
                            cpu_markers.masks.clear();
                        }
                        if points_on_gpu {
                            cpu_markers.points.clear();
                        }
                        let composite_annotations = !executed_composition
                            .is_consumed(CompositionSemantic::ProjectedAnnotations)
                            || !executed_composition
                                .is_consumed(CompositionSemantic::WorldAnnotations);
                        let attachments = composite_scene_overlays(
                            session,
                            request,
                            native,
                            &cpu_markers,
                            composite_annotations,
                            false,
                        )?;
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| format!("native composition contract failed: {error:?}"),
                        )?;
                        let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_portable_volume_transport(
                            &attachments,
                            wants_depth,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    if !read_depth {
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| {
                                format!("native backend omitted required composition: {error:?}")
                            },
                        )?;
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_palace_volume_transport(
                            &native.attachments,
                            false,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms: 0.0,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    eprintln!(
                        "Palace native route returned no depth attachment for {}",
                        root.display()
                    );
                }
                Err(error) => eprintln!(
                    "Palace native route declined {} after capability admission: {error}",
                    root.display()
                ),
            }
        } else if palace_native.is_some() {
            eprintln!(
                "Palace native route capability check declined {}",
                root.display()
            );
        }
        #[cfg(not(feature = "renderer-portable"))]
        return Err(
            "portable server renderer is not installed in this server build and the native route did not admit the scene"
                .into(),
        );
        #[cfg(feature = "renderer-portable")]
        {
            let chunks_before = session.chunk_cache_stats();
            let pages_before = session.page_cache_stats();
            let portable_gpu_before = session.portable_gpu_total_ms();
            let portable_phases_before = session.portable_host_phase_totals();
            let portable_started = Instant::now();
            let portable_result =
                execute_portable_render_plan(session, request, markers, &render_plan);
            match portable_result {
                Ok((plan, executed_frame)) => {
                    if executed_frame.execution.backend != plan.backend {
                        return Err(format!(
                            "renderer receipt backend {} differs from admitted {}",
                            executed_frame.execution.backend.name(),
                            plan.backend.name()
                        ));
                    }
                    let route = executed_frame.renderer;
                    let mut executed_composition = executed_frame.backend_composition;
                    let composition = plan.composition_for(&executed_composition);
                    let route_ms = portable_started.elapsed().as_secs_f64() * 1_000.0;
                    let portable_gpu_ms =
                        (session.portable_gpu_total_ms() - portable_gpu_before).max(0.0);
                    let portable_phases_after = session.portable_host_phase_totals();
                    let portable_phases = PortablePhaseTelemetry {
                        pack_ms: (portable_phases_after.pack_ms - portable_phases_before.pack_ms)
                            .max(0.0),
                        prepare_ms: (portable_phases_after.prepare_ms
                            - portable_phases_before.prepare_ms)
                            .max(0.0),
                        submit_wait_ms: (portable_phases_after.submit_wait_ms
                            - portable_phases_before.submit_wait_ms)
                            .max(0.0),
                        decode_ms: (portable_phases_after.decode_ms
                            - portable_phases_before.decode_ms)
                            .max(0.0),
                        passes: portable_phases_after
                            .passes
                            .saturating_sub(portable_phases_before.passes),
                    };
                    let chunks_after = session.chunk_cache_stats();
                    let pages_after = session.page_cache_stats();
                    let cache = RenderCacheTelemetry {
                        chunk_hits: chunks_after.0.saturating_sub(chunks_before.0),
                        chunk_misses: chunks_after.1.saturating_sub(chunks_before.1),
                        page_hits: pages_after.0.saturating_sub(pages_before.0),
                        page_misses: pages_after.1.saturating_sub(pages_before.1),
                    };
                    let renderer = match route {
                        RouteRenderer::Demand => "portable-demand",
                        RouteRenderer::Palace => "portable-palace",
                        RouteRenderer::Native => "portable-native",
                    };
                    let overlay_started = Instant::now();
                    let composite_annotations = !executed_composition
                        .is_consumed(CompositionSemantic::ProjectedAnnotations)
                        || !executed_composition.is_consumed(CompositionSemantic::WorldAnnotations);
                    let attachments = composite_scene_overlays(
                        session,
                        request,
                        executed_frame.attachments,
                        markers,
                        composite_annotations,
                        executed_frame.physical_surfaces_are_integrated,
                    )?;
                    finish_composition(&composition, &mut executed_composition).map_err(
                        |error| format!("portable composition contract failed: {error:?}"),
                    )?;
                    stage.release();
                    let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                    let encode_started = Instant::now();
                    let (png, pfm) =
                        encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
                    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                    return Ok(VolumeRenderFrame {
                        png,
                        mime_type: image_codec.mime_type(),
                        codec: image_codec,
                        ray_distance_pfm: pfm,
                        renderer,
                        native_timings: None,
                        portable_gpu_ms,
                        attachment_ms: route_ms,
                        overlay_ms,
                        encode_ms,
                        annotation_projection_ms: 0.0,
                        cache,
                        portable_phases,
                    });
                }
                // The store's chunks defeat every route, Vulkan included: report it, do not try.
                Err(portable_error)
                    if is_unrenderable(&portable_error)
                        || newvolim_portable::comparison_slice::needs_common_frame(session) =>
                {
                    return Err(portable_error);
                }
                Err(portable_error) => {
                    // A root-only Vulkan retry cannot preserve the selected source channel, LUT,
                    // transfer function, transforms or overlays. Returning the route failure is
                    // preferable to a plausible-looking but scientifically different frame.
                    return Err(format!(
                        "{portable_error} (no semantics-preserving fallback was admitted)"
                    ));
                }
            }
        }
    }
    #[cfg(not(feature = "renderer-native"))]
    {
        let _ = (
            palace_native,
            root,
            size,
            controls,
            wants_depth,
            image_codec,
            stage,
        );
        Err("native Palace renderer is not installed in this server build".into())
    }
    #[cfg(feature = "renderer-native")]
    {
        let attachments = render_palace_native(palace_native, root, size, controls)?;
        stage.release();
        let (png, pfm) = encode_palace_volume_transport(&attachments, wants_depth, image_codec)?;
        Ok(VolumeRenderFrame {
            png,
            mime_type: image_codec.mime_type(),
            codec: image_codec,
            ray_distance_pfm: pfm,
            renderer: "vulkan",
            native_timings: None,
            portable_gpu_ms: 0.0,
            attachment_ms: 0.0,
            overlay_ms: 0.0,
            encode_ms: 0.0,
            annotation_projection_ms: 0.0,
            cache: Default::default(),
            portable_phases: Default::default(),
        })
    }
}

#[cfg(feature = "renderer-native")]
fn render_palace_native(
    service: Option<&PalaceNativeService>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<palace_png::FrameAttachments, String> {
    match service {
        Some(service) => service
            .render(
                root,
                size,
                controls,
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                None,
                ProgressiveFramePolicy::default(),
            )
            .map(|result| result.attachments),
        None => render_local_zarr_with_camera_attachments(root, size, controls)
            .map_err(|error| error.to_string()),
    }
}

struct RenderedRefinement {
    render_ms: f64,
    renderer: &'static str,
    progress: &'static str,
    native_timings: palace_frame::PersistentRenderTimings,
    queue_ms: f64,
}

// Orthogonal movie/export work still uses the serialized render worker even though interactive
// panes use raw source chunks. Keep this internal result distinct from the removed legacy HTTP
// slice contract.
#[cfg(test)]
struct RenderedOrthogonal {
    png: [Vec<u8>; 3],
    render_ms: f64,
    voxel_shape_xyz: [u32; 3],
    crosshair_xyz: [u32; 3],
    viewport: bool,
}

enum RenderOutput {
    Volume(RenderedFrame),
    #[cfg(test)]
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

type RenderResult = Result<RenderOutput, String>;

struct RenderCompletion {
    dispatch_id: u64,
    response: oneshot::Sender<RenderResult>,
    result: RenderResult,
}

/// Signals that one job has finished all serialized GPU/Palace work. Its CPU overlay/encoding
/// tail may still be running, so the dispatcher can overlap that tail with the next GPU frame.
struct RenderStageRelease {
    dispatch_id: u64,
    sender: mpsc::UnboundedSender<u64>,
    released: bool,
}

impl RenderStageRelease {
    fn detached() -> Self {
        let (sender, _receiver) = mpsc::unbounded_channel();
        Self {
            dispatch_id: 0,
            sender,
            released: false,
        }
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.sender.send(self.dispatch_id);
        }
    }
}

impl Drop for RenderStageRelease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Maximum accepted control message. Frame bytes travel server-to-client and are separately
/// bounded by [`MAX_FRAME_PIXELS`]; this limits untrusted JSON before deserialization.
const MAX_SOCKET_REQUEST_BYTES: usize = 64 * 1024;

/// Hard upper bound for one metadata document or chunk served to browser clients. The direct
/// browser page pool is 4 MiB today, but metadata can be larger; callers must not turn this
/// local service into an unbounded file reader.
const MAX_ZARR_ASSET_BYTES: u64 = 16 * 1024 * 1024;

use http::error::{canonical_internal, CanonicalApiError};

mod dataset_api;
use dataset_api::add_annotation;
use dataset_api::add_dataset_layer;
#[cfg(test)]
use dataset_api::annotation_dataset;
use dataset_api::annotation_layer;
use dataset_api::annotation_layers;
use dataset_api::annotation_projection;
use dataset_api::annotation_roi_tables;
use dataset_api::apply_channel_edit;
use dataset_api::apply_layer_visibility;
use dataset_api::bind_instance_annotations;
use dataset_api::browser_scene_chunks;
use dataset_api::browser_scene_plan;
use dataset_api::browser_source_chunks;
use dataset_api::browser_source_plan;
use dataset_api::clear_physical_objects;
use dataset_api::create_annotation_layer;
use dataset_api::dataset_channels;
use dataset_api::dataset_image_descriptor;
use dataset_api::dataset_image_group;
use dataset_api::dataset_image_metadata;
use dataset_api::dataset_instance_overlays;
use dataset_api::dataset_object_markers;
use dataset_api::dataset_settings;
use dataset_api::delete_annotation;
use dataset_api::delete_annotation_layer;
use dataset_api::detach_annotation;
use dataset_api::edit_physical_object;
use dataset_api::export_annotation_geojson;
use dataset_api::health;
use dataset_api::import_annotation_geojson;
use dataset_api::import_annotation_roi;
use dataset_api::import_physical_objects;
use dataset_api::instance_annotation_layers;
use dataset_api::instance_annotation_owners;
use dataset_api::landmark_surface_pick;
use dataset_api::metadata_key_summaries;
use dataset_api::move_dataset_layer;
#[cfg(test)]
use dataset_api::parse_focus_query;
#[cfg(test)]
use dataset_api::parse_orientation_query;
use dataset_api::patch_dataset_metadata;
use dataset_api::physical_objects;
use dataset_api::placed_instance_overlays;
use dataset_api::protocol_metadata_document;
use dataset_api::remove_dataset_layer;
use dataset_api::remove_physical_object;
use dataset_api::renest_annotation_layer;
use dataset_api::replace_annotation_state;
use dataset_api::replace_dataset_image_metadata;
use dataset_api::resolved_image_group;
use dataset_api::restore_image_comparison;
use dataset_api::retire_source_stream;
use dataset_api::save_annotation_layer;
use dataset_api::save_annotation_roi;
use dataset_api::save_annotation_to;
use dataset_api::scene_settings;
use dataset_api::set_annotation_visibility;
use dataset_api::set_dataset_channel;
use dataset_api::set_dataset_image_display_state;
use dataset_api::set_dataset_layer_placement;
use dataset_api::set_dataset_layer_transform;
use dataset_api::set_dataset_layer_visibility;
use dataset_api::set_dataset_settings;
use dataset_api::update_annotation;
use dataset_api::validated_image_placement;

mod view_routes;
use view_routes::auth_gate;
use view_routes::auth_guest_login;
use view_routes::auth_login;
use view_routes::auth_logout;
use view_routes::auth_policy;
use view_routes::auth_session;
use view_routes::create_annotation_snapshot;
use view_routes::create_bookmark;
use view_routes::create_movie;
use view_routes::delete_bookmark;
use view_routes::delete_movie;
use view_routes::get_annotation_snapshot;
use view_routes::get_bookmark;
use view_routes::get_model_preview_artifact;
use view_routes::get_movie;
use view_routes::get_shared_view;
use view_routes::list_annotation_snapshots;
use view_routes::list_bookmarks;
use view_routes::list_models;
use view_routes::list_movies;
use view_routes::list_shared_views;
use view_routes::movie_keyframe_thumbnail;
use view_routes::object_table_revision;
use view_routes::revoke_shared_view;
use view_routes::set_model_alias;
use view_routes::set_model_archived;
use view_routes::share_bookmark;
use view_routes::share_current_view;
use view_routes::update_bookmark;
use view_routes::update_movie;
use view_routes::zarr_metadata_revision;

mod job_routes;
use job_routes::append_upload;
use job_routes::approve_job_review;
use job_routes::cancel_job;
use job_routes::cancel_job_batch;
use job_routes::clear_completed_jobs;
use job_routes::clear_job;
use job_routes::compatible_job_definitions;
use job_routes::complete_upload;
use job_routes::create_job_launch_draft;
use job_routes::create_upload;
use job_routes::delete_job_launch_draft;
use job_routes::delete_upload;
use job_routes::get_job_launch_draft;
use job_routes::get_upload;
use job_routes::job_artifact;
use job_routes::job_batch_summary;
use job_routes::job_definition_compatibility;
use job_routes::job_definitions;
use job_routes::job_detail;
use job_routes::job_events;
use job_routes::job_label_preview;
use job_routes::job_label_preview_plane_tile;
use job_routes::job_label_preview_tile;
use job_routes::job_output_roots;
use job_routes::job_progress;
use job_routes::job_projection;
use job_routes::job_projection_notifications;
use job_routes::job_stderr;
use job_routes::job_stdout;
use job_routes::list_jobs;
use job_routes::patch_job_launch_draft;
use job_routes::pause_job;
use job_routes::reject_job_review;
use job_routes::resume_job;
use job_routes::retry_job;
use job_routes::retry_job_cleanup;
use job_routes::submit_job;
use job_routes::submit_job_batch;

#[cfg(test)]
use crate::catalog::routes::catalog_directories;
#[cfg(test)]
use crate::catalog::routes::catalog_directory;
use crate::catalog::routes::catalog_scan_status;
use crate::catalog::routes::catalog_service;
use crate::catalog::routes::create_catalog_directory;
#[cfg(test)]
use crate::catalog::routes::dataset_publication_changed;
use crate::catalog::routes::get_plate;
use crate::catalog::routes::invalidate_dataset;
use crate::catalog::routes::list_catalog_directories;
use crate::catalog::routes::list_datasets;
use crate::catalog::routes::list_plates;
use crate::catalog::routes::mark_catalog_scan_failed;
use crate::catalog::routes::move_catalog_datasets;
#[cfg(test)]
use crate::catalog::routes::move_catalog_paths;
#[cfg(test)]
use crate::catalog::routes::plate_detail;
use crate::catalog::routes::refresh_dataset_metadata_catalog;
use crate::catalog::routes::rescan_datasets;
use crate::catalog::routes::restore_persisted_catalog;
#[cfg(test)]
use crate::catalog::routes::validate_catalog_components;

use crate::sam::routes::apply_sam_image_recipe;
use crate::sam::routes::clear_sam_work_area;
use crate::sam::routes::create_sam_mask_session;
use crate::sam::routes::create_sam_work_area;
use crate::sam::routes::delete_sam_mask_session;
use crate::sam::routes::delete_sam_work_area;
use crate::sam::routes::get_sam_work_area;
use crate::sam::routes::get_sam_work_area_preview;
use crate::sam::routes::list_sam_work_areas;
use crate::sam::routes::patch_sam_mask_session;
use crate::sam::routes::sam_accept;
use crate::sam::routes::sam_cancel_propagation;
use crate::sam::routes::sam_commit_propagation;
use crate::sam::routes::sam_correct_propagation;
use crate::sam::routes::sam_preview;
use crate::sam::routes::sam_propagation_slice;
use crate::sam::routes::sam_propagation_status;
use crate::sam::routes::sam_start_propagation;
use crate::sam::routes::update_sam_work_area;

mod plates;
use plates::model::{PlateCatalog, PlateRecord};

mod collection_routes;
use collection_routes::get_collection;
use collection_routes::get_collection_embedding;
use collection_routes::get_collection_object_crop;
use collection_routes::list_collections;
use collection_routes::lookup_collection_objects;
use collection_routes::query_collection_embedding;
use collection_routes::query_collection_histogram;
use collection_routes::refresh_collection_metadata;
use collection_routes::rescan_collections;

mod dataset_routes;
use dataset_routes::apply_tile_recipe;
use dataset_routes::dataset_features;
use dataset_routes::dataset_label_plane_ids;
use dataset_routes::dataset_label_review;
use dataset_routes::dataset_label_review_item;
use dataset_routes::dataset_label_value;
use dataset_routes::dataset_lineage_annotations;
use dataset_routes::dataset_object_export;
use dataset_routes::dataset_object_gate_evaluate;
use dataset_routes::dataset_object_gate_plot;
use dataset_routes::dataset_object_item;
use dataset_routes::dataset_object_review;
use dataset_routes::dataset_object_row;
use dataset_routes::dataset_objects;
use dataset_routes::dataset_plane_profile;
use dataset_routes::dataset_region_counts;
use dataset_routes::dataset_segment_info;
use dataset_routes::dataset_segment_map;
use dataset_routes::dataset_segmentation_trash;
use dataset_routes::dataset_thumbnail;
use dataset_routes::dataset_tracking_band;
use dataset_routes::dataset_tracking_lineage;
use dataset_routes::dataset_tracking_overview;
use dataset_routes::dataset_tracking_resolve;
use dataset_routes::dataset_tracking_series;
use dataset_routes::dataset_tracking_series_batch;
use dataset_routes::dataset_tracking_track;
use dataset_routes::dataset_tracking_trails;
use dataset_routes::detach_dataset_fragment;
use dataset_routes::merge_dataset_segments;
use dataset_routes::mutate_dataset_label_review;
use dataset_routes::mutate_dataset_lineage_annotations;
use dataset_routes::mutate_dataset_object_review;
use dataset_routes::mutate_dataset_object_review_from_gate;
use dataset_routes::mutate_dataset_tracking;
use dataset_routes::paint_dataset_label;
#[cfg(test)]
use dataset_routes::parse_profile_channels;
use dataset_routes::read_zarr_asset;
use dataset_routes::redo_dataset_segment_map;
use dataset_routes::restore_dataset_segmentation;
use dataset_routes::split_dataset_segment;
use dataset_routes::trash_dataset_segmentation;
use dataset_routes::undo_dataset_segment_map;
use dataset_routes::XY_TILE_EDGE;

type LabelValueQuery = endpoints::LabelValueQuery;
type RegionQuery = endpoints::RegionQuery;
type ThumbnailQuery = endpoints::ThumbnailQuery;
type PlaneProfileQuery = endpoints::PlaneProfileQuery;

use catalog::discovery::build_incremental_registry;
use catalog::discovery::dataset_list_entries;
#[cfg(test)]
use catalog::discovery::discover_catalog_source;
use catalog::discovery::hydrate_dataset_metadata;
use catalog::discovery::is_dataset_name;
use catalog::discovery::parse_catalog_sources;
use catalog::discovery::parse_dataset_registry;
use catalog::discovery::parse_job_output_roots;
use catalog::discovery::unified_dataset_name;
use catalog::discovery::unique_catalog_source_id;
use catalog::discovery::walk_catalog_subtree;
use catalog::discovery::with_overlay_entries;
use catalog::discovery::zarr_asset_path;

#[cfg(test)]
use crate::render::routes::close_render_session;
#[cfg(test)]
use crate::render::routes::dataset_xyz_extent;
#[cfg(test)]
use crate::render::routes::enqueue_render;
use crate::render::routes::frame_socket;
use crate::render::routes::render_dispatcher;
use crate::render::routes::render_frame;
#[cfg(test)]
use crate::render::routes::request_crosshair;
#[cfg(test)]
use crate::render::routes::resolve_frame_dataset;
use crate::render::routes::session_object_markers;
#[cfg(test)]
use crate::render::routes::validate_frame_extent;
use crate::render::routes::validate_render_extent;

struct SocketRenderCompletion {
    generation: u64,
    request: FrameRequest,
    preview_sent: bool,
    refinement_passes: u16,
    refinement: RefinementTelemetry,
    work: VolumeRenderWork,
    prepared_scene: Arc<std::sync::OnceLock<PreparedScientificScene>>,
    source_authorities: Vec<newvolim_protocol::LayerSourceAuthority>,
    result: Result<RenderOutput, CanonicalApiError>,
}

#[derive(Clone, Copy, Debug, Default)]
struct RefinementTelemetry {
    passes: u16,
    render_ms: f64,
    gpu_ms: f64,
    queue_ms: f64,
    /// Work since the last image sent to the browser. Long convergence publishes a checkpoint
    /// when this reaches the bounded interval; short convergence still emits only preview/final.
    since_present_ms: f64,
}

use crate::render::native::service::PalaceNativeConfig;
use crate::render::native::service::PalaceNativeService;

use crate::render::frame::prepared_scene::PreparedSceneBuilder;

use crate::render::dispatcher::pending::PendingJobs;
#[cfg(test)]
use crate::render::dispatcher::pending::MAX_PENDING_SESSIONS;
#[cfg(test)]
use crate::render::dispatcher::pending::PENDING_SESSION_LIMIT_MESSAGE;
#[cfg(test)]
use crate::render::dispatcher::pending::SESSION_CLOSED_MESSAGE;
#[cfg(test)]
use crate::render::dispatcher::pending::SUPERSEDED_MESSAGE;

#[cfg(test)]
mod tests;

mod sam;

mod catalog;

mod render;
