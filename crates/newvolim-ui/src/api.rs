//! Low-frequency HTTP/JSON contracts used by the browser. High-frequency 3D scene, camera and
//! frame traffic lives in `newvolim-protocol::render_wire`, so native and WASM code cannot drift
//! through hand-maintained field names or Base64 envelopes. The remaining JSON is camelCase and
//! its spelling is pinned by native tests.

pub use newvolim_protocol::decode_source_chunks_binary as source_chunks_from_le_bytes;
pub use newvolim_protocol::{
    decode_sam_preview_binary, encode_sam_mask_patch, AnalysisView, AnnotationClassDefinition,
    AnnotationClassSchema, AnnotationDataSplit, AnnotationLayerCreateRequest, AnnotationLayerKind,
    AnnotationSnapshotCreate, AnnotationSnapshotSelection, AnnotationSnapshotSummary, AuthSession,
    Axis3, Bookmark, BookmarkCreate, BookmarkSummary, BookmarkUpdate, BoundsColumnNames,
    BuildCollectionJobPayload, BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse,
    CatalogCreateDirectoryRequest, CatalogDirectoryList, CatalogMoveDatasetsRequest,
    CellposeJobPayload, CollectionColorEncoding, CollectionColumnRole, CollectionColumnScope,
    CollectionColumnType, CollectionEmbeddingComputation, CollectionEmbeddingQuery,
    CollectionHistogram, CollectionHistogramRequest, CollectionId, CollectionJobEmbedding,
    CollectionJobSource, CollectionManifest, CollectionRangePredicate, CollectionSummary,
    CompatibleJobDefinitions, CompatibleJobDefinitionsRequest, ConversionCompression,
    ConversionDownsampling, ConvertOmeZarrJobPayload, CreateJobLaunchDraftRequest,
    DatasetCatalogMetadata, DatasetId, DatasetImageMetadata, DatasetInputRef, DatasetVersion,
    DaughterOutcome, DaughterOutcomeSuggestion, DivisionAnnotation, DivisionOutcome, EmbeddingId,
    EmbeddingPoint, EmbeddingSample, ImageChannelDisplayState, ImageInstanceAddRequest,
    ImageInstanceDisplayState, ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit,
    ImageInstanceOverlays, ImageInstancePlacementEdit, ImageInstanceTransformEdit,
    ImageMetadataDocument, ImageMetadataKeySummary, ImageMetadataPatchOperation,
    ImageMetadataPatchStatus, ImageMetadataProperty, InputRole, JobBatchSubmission,
    JobBatchSubmissionResult, JobCompatibilityRequest, JobCompatibilityResult,
    JobDefinitionContractSummary, JobDefinitionId, JobDefinitionSummary, JobDefinitionVersion,
    JobDetail, JobEventPage, JobInputSelection, JobLabelPreviewSummary, JobLaunchDraft,
    JobLaunchDraftId, JobLaunchSource, JobLifecycleState, JobLogSlice, JobNotification,
    JobOutputConflictPolicy, JobOutputRootSummary, JobOutputTarget, JobPhaseProgress,
    JobRunProgress, JobSubmission, JobSummary, JobTileState, JobViewerLink,
    LabelPaintConflictPolicy, LabelPaintRequest, LabelPaintResponse, LabelPaintTarget,
    LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData, LandmarkPosition,
    LandmarkSurfacePickRequest, LandmarkSurfacePickResponse, LandmarkSurfaceTarget,
    LineageAnnotationMutation, LineageAnnotationOperation, LineageAnnotationSnapshot,
    LineagePropertyTarget, LineagePropertyValue, LocatedObject, LocatorCoordinateSpace,
    LoginRequest, MeasureLabelsJobPayload, ModelAliasRequest, ModelArchiveRequest,
    ModelTrainingScope, MovieCamera, MovieChannelState, MovieEasing, MovieLabelState,
    MovieLayerKind, MovieLayerState, MovieOutputFormat, MovieOverlayState, MovieProject,
    MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate, MovieProjection,
    MovieRenderJobPayload, MovieRenderQuality, MovieRenderSettings, MovieSceneKeyframe,
    MovieSelectedLabel3dMode, MovieTrack, ObjectLocator, ObjectOverlayRequest, ObjectRef,
    ObservationLookupRequest, OrthogonalPlane, PerPlane, PlaneFrame, QuaternionKeyframe,
    RegisterMergeJobPayload, ReplaceImageMetadataRequest, RequestedJobResources,
    RequestedOutputPlacement, ReviewMutation, ReviewOperation, RigidPlacement, SamAcceptMode,
    SamAcceptRequest, SamAcceptResponse, SamBoxPrompt, SamMaskCandidate, SamMaskMode, SamMaskPatch,
    SamMaskPatchHeader, SamMaskSessionCreate, SamMaskSessionRef, SamMaskSessionState, SamMaskShape,
    SamMaskStroke, SamMaskTileDescriptor, SamMaskTilePlanes, SamPointPrompt, SamPreviewRequest,
    SamPreviewResponse, SamPromptSet, SamPropagationCommitRequest, SamPropagationCorrection,
    SamPropagationDirection, SamPropagationRequest, SamPropagationState, SamPropagationStatus,
    SamRleMask, SamWholeImageJobPayload, SamWorkArea, SamWorkAreaChannel, SamWorkAreaCreate,
    SamWorkAreaImageRecipe, SamWorkAreaUpdate, SavedChannelWindow, SavedGateClause,
    SavedGateDefinition, SavedGatePlot, SavedImageInstance, SavedPanePreset, ScalarKeyframe,
    SceneSnapshot, SegmentationModelRevision, SegmentationPromptCapability, SelectedLabel3dRequest,
    SelectedLabel3dSelection, ShareCurrentView, ShareLink, SharedView, SharedViewSummary,
    SourceChunkValues, SourcePlaneChunksRequest, StardistJobPayload, TrackingEditRequest,
    TrackingEditResponse, TrainSamDecoderJobPayload, U32Keyframe, UploadCreateRequest,
    UploadFileSpec, UploadSessionSummary, Vec3Keyframe, ViewerSnapshot, WorkspaceView,
    COLLECTION_MANIFEST_VERSION, MOVIE_SCHEMA_VERSION, SAM_MASK_PATCH_CONTENT_TYPE,
    SAM_MASK_TILE_SIDE, VIEWER_SNAPSHOT_VERSION,
};
use newvolim_protocol::{LabelTileQuery, ObjectsQuery};
use newvolim_scene::qupath::Annotation;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub fn jobs_url(origin: &str) -> String {
    format!("{origin}/v1/jobs")
}

pub fn completed_jobs_url(origin: &str) -> String {
    format!("{}/completed", jobs_url(origin))
}

pub fn collections_url(origin: &str) -> String {
    format!("{origin}/v1/collections")
}

pub fn collection_url(origin: &str, id: &str) -> String {
    format!("{}/{}", collections_url(origin), encode_path(id))
}

pub fn collection_refresh_metadata_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/refresh-metadata",
        collections_url(origin),
        encode_path(id)
    )
}

pub fn collection_embedding_url(origin: &str, id: &str, embedding_id: &str, limit: u32) -> String {
    format!(
        "{}/{}/embeddings/{}?limit={limit}",
        collections_url(origin),
        encode_path(id),
        encode_path(embedding_id)
    )
}

pub fn collection_embedding_query_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/embedding",
        collections_url(origin),
        encode_path(id)
    )
}

pub fn collection_histogram_query_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/histogram",
        collections_url(origin),
        encode_path(id)
    )
}

pub fn collection_object_lookup_url(origin: &str, id: &str) -> String {
    format!(
        "{}/{}/query/objects",
        collections_url(origin),
        encode_path(id)
    )
}

pub fn collection_object_crop_url(
    origin: &str,
    collection_id: &str,
    collection_created_at_ms: u64,
    object: &ObjectRef,
    source_revision: &str,
    side: u32,
    contrast: [f64; 2],
    inverted: bool,
) -> String {
    let mut url = format!(
        "{}/{}/object-crop?collectionCreatedAtMs={collection_created_at_ms}&datasetId={}&tableId={}&identityDomain={}&objectId={}&side={side}&contrastLow={}&contrastHigh={}&invert={inverted}",
        collections_url(origin),
        encode_path(collection_id),
        encode_path(&object.dataset_id.0),
        encode_path(&object.table_id.0),
        encode_path(&object.identity_domain.0),
        object.object_id,
        contrast[0],
        contrast[1],
    );
    if let Some(timepoint) = object.timepoint {
        url.push_str(&format!("&timepoint={timepoint}"));
    }
    url.push_str("&sourceRevision=");
    url.push_str(&encode_path(source_revision));
    url
}

pub fn label_paint_url(origin: &str, dataset: &str, label: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/labels/{}/paint",
        encode_path(dataset),
        encode_path(label)
    )
}

pub fn movies_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/movies", encode_path(dataset))
}

pub fn bookmarks_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/bookmarks", encode_path(dataset))
}

pub fn bookmark_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/{}", bookmarks_url(origin, dataset), encode_path(id))
}

pub fn bookmark_share_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{}/shares",
        bookmarks_url(origin, dataset),
        encode_path(id)
    )
}

pub fn shared_views_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/shared-views", encode_path(dataset))
}

pub fn shared_view_url(origin: &str, token: &str) -> String {
    format!("{origin}/v1/shared-views/{}", encode_path(token))
}

pub fn movie_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/{}", movies_url(origin, dataset), encode_path(id))
}

pub fn movie_keyframe_thumbnail_url(
    origin: &str,
    dataset: &str,
    movie_id: &str,
    keyframe_id: &str,
    revision: u64,
) -> String {
    format!(
        "{}/{}/keyframes/{}/thumbnail?v={revision}",
        movies_url(origin, dataset),
        encode_path(movie_id),
        encode_path(keyframe_id),
    )
}

pub fn job_label_preview_url(origin: &str, id: &str) -> String {
    format!("{origin}/v1/jobs/{}/preview", encode_path(id))
}

pub fn job_label_preview_tile_url(
    origin: &str,
    id: &str,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    generation: u64,
    z: u32,
) -> String {
    format!(
        "{origin}/v1/jobs/{}/preview/tiles/xy/{level}/{tile_x}/{tile_y}?v={generation}&opacity=1&z={z}",
        encode_path(id)
    )
}

pub fn job_label_preview_plane_tile_url(
    origin: &str,
    id: &str,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    generation: u64,
) -> String {
    format!(
        "{origin}/v1/jobs/{}/preview/tiles/{}/{level}/{cut}/{tile_u}/{tile_v}?v={generation}&opacity=1",
        encode_path(id),
        plane.route_token()
    )
}

pub fn jobs_socket_url(origin: &str) -> String {
    let host = origin.trim_end_matches('/');
    match host.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}/v1/jobs/notifications"),
        None => format!(
            "ws://{}/v1/jobs/notifications",
            host.trim_start_matches("http://")
        ),
    }
}

pub fn job_url(origin: &str, id: &str) -> String {
    format!("{}/{}", jobs_url(origin), encode_path(id))
}

pub fn job_action_url(origin: &str, id: &str, action: &str) -> String {
    format!("{}/{action}", job_url(origin, id))
}

pub fn job_progress_url(origin: &str, id: &str) -> String {
    format!("{}/progress", job_url(origin, id))
}

pub fn job_artifact_url(origin: &str, id: &str, name: &str) -> String {
    format!("{}/artifacts/{}", job_url(origin, id), encode_path(name))
}

pub fn job_events_url(origin: &str, id: &str, since: u64, limit: usize) -> String {
    format!("{}/events?since={since}&limit={limit}", job_url(origin, id))
}

pub fn job_log_url(origin: &str, id: &str, stream: &str, offset: u64, limit: usize) -> String {
    format!(
        "{}/{stream}?offset={offset}&limit={limit}",
        job_url(origin, id)
    )
}

pub fn job_definitions_url(origin: &str) -> String {
    format!("{origin}/v1/job-definitions")
}

pub fn job_compatibility_url(origin: &str) -> String {
    format!("{origin}/v2/job-definitions/compatibility")
}

pub fn compatible_job_definitions_url(origin: &str) -> String {
    format!("{origin}/v2/job-definitions/compatible")
}

pub fn job_launch_drafts_url(origin: &str) -> String {
    format!("{origin}/v2/job-launch-drafts")
}

pub fn job_launch_draft_url(origin: &str, id: &str) -> String {
    format!("{}/{}", job_launch_drafts_url(origin), encode_path(id))
}

pub fn job_batches_url(origin: &str) -> String {
    format!("{origin}/v2/job-batches")
}

pub fn job_output_roots_url(origin: &str) -> String {
    format!("{origin}/v1/job-output-roots")
}

pub fn auth_session_url(origin: &str) -> String {
    format!("{origin}/v1/auth/session")
}

pub fn auth_login_url(origin: &str) -> String {
    format!("{origin}/v1/auth/login")
}

pub fn auth_guest_url(origin: &str) -> String {
    format!("{origin}/v1/auth/guest")
}

pub fn auth_logout_url(origin: &str) -> String {
    format!("{origin}/v1/auth/logout")
}

pub fn models_url(origin: &str) -> String {
    format!("{origin}/v1/models")
}

pub fn model_aliases_url(origin: &str) -> String {
    format!("{origin}/v1/model-aliases")
}

pub fn model_archive_url(origin: &str, model_id: &str, revision_id: &str) -> String {
    format!(
        "{origin}/v1/models/{}/revisions/{}/archive",
        encode_path(model_id),
        encode_path(revision_id)
    )
}

pub fn annotation_snapshots_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/annotation-snapshots",
        encode_path(dataset)
    )
}

pub fn sam_preview_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/sam/preview", encode_path(dataset))
}

pub fn sam_work_areas_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/sam/work-areas",
        encode_path(dataset)
    )
}

pub fn sam_work_area_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{id}",
        sam_work_areas_url(origin, dataset),
        id = encode_path(id)
    )
}

pub fn sam_work_area_preview_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/preview", sam_work_area_url(origin, dataset, id))
}

pub fn sam_work_area_prompts_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/prompts", sam_work_area_url(origin, dataset, id))
}

pub fn sam_accept_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/sam/accept", encode_path(dataset))
}

pub fn sam_mask_sessions_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/sam/mask-sessions",
        encode_path(dataset)
    )
}

pub fn sam_mask_session_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{}",
        sam_mask_sessions_url(origin, dataset),
        encode_path(id)
    )
}

pub fn sam_propagations_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/sam/propagations",
        encode_path(dataset)
    )
}

pub fn sam_propagation_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{}/{id}",
        sam_propagations_url(origin, dataset),
        id = encode_path(id)
    )
}

pub fn sam_propagation_slice_url(origin: &str, dataset: &str, id: &str, z: u32) -> String {
    format!("{}/slices/{z}", sam_propagation_url(origin, dataset, id))
}

pub fn sam_propagation_correct_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/correct", sam_propagation_url(origin, dataset, id))
}

pub fn sam_propagation_commit_url(origin: &str, dataset: &str, id: &str) -> String {
    format!("{}/commit", sam_propagation_url(origin, dataset, id))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationLayer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    pub annotations: Vec<Annotation>,
    pub dirty: bool,
    pub save_target: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub dataset_id: String,
    #[serde(default)]
    pub source_revision: String,
    #[serde(default)]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationSaveReport {
    pub target: String,
    pub format: String,
    pub flattened: usize,
    pub rows: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoiSaveReport {
    pub target: String,
    pub flattened: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoiTableSummary {
    pub name: String,
    pub backend: String,
    pub supported: bool,
}

pub fn physical_objects_url(origin: &str, dataset: &str) -> String {
    format!(
        "{}/v1/datasets/{}/physical-objects",
        origin.trim_end_matches('/'),
        encode_path(dataset)
    )
}

pub fn annotation_layers_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/annotations", encode_path(dataset))
}

pub fn annotation_layer_url(origin: &str, dataset: &str, layer: u64) -> String {
    format!("{}/{layer}", annotation_layers_url(origin, dataset))
}

pub fn landmark_surface_pick_url(origin: &str, dataset: &str) -> String {
    format!(
        "{}/v1/datasets/{}/landmarks/surface-pick",
        origin.trim_end_matches('/'),
        encode_path(dataset)
    )
}

pub fn annotation_projection_url(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    zoom: f32,
    orientation: [f32; 4],
    focus_xyz: Option<[f32; 3]>,
) -> String {
    let mut url = format!(
        "{}/projection?width={width}&height={height}&zoom={zoom}&orientation={}",
        annotation_layers_url(origin, dataset),
        orientation
            .iter()
            .map(f32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    if let Some(focus) = focus_xyz {
        url.push_str("&focusXyz=");
        url.push_str(
            &focus
                .iter()
                .map(f32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    url
}

/// `GET /v1/datasets/{d}/objects-3d`: the binary 3D marker set of the given overlays
/// (`newvolim_residency::points::MarkerSet`), decimated to `budget`. `generation` only busts
/// the browser cache after review edits.
pub fn object_markers_url(
    origin: &str,
    dataset: &str,
    overlays: &[ObjectOverlayRequest],
    labels: &[SelectedLabel3dRequest],
    budget: usize,
    generation: u64,
) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects-3d?render=markers-v6&budget={budget}&v={generation}&overlays={}&labels={}",
        encode_path(dataset),
        encode_path(&serde_json::to_string(overlays).unwrap_or_default()),
        encode_path(&serde_json::to_string(labels).unwrap_or_default())
    )
}

/// `PUT /v1/datasets/{d}/layers/{layer}/visibility` with `{"visible": bool}`.
pub fn layer_visibility_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!(
        "{origin}/v1/datasets/{}/layers/{layer_id}/visibility",
        encode_path(dataset)
    )
}

pub fn layer_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!(
        "{origin}/v1/datasets/{}/layers/{layer_id}",
        encode_path(dataset)
    )
}

pub fn layer_order_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/order", layer_url(origin, dataset, layer_id))
}

/// Unique per page load, including duplicate tabs. Source identity is independent of this key.
#[cfg(target_arch = "wasm32")]
pub fn view_scope() -> String {
    thread_local! { static TOKEN: String = format!("view-{:x}-{:x}", js_sys::Date::now() as u64, (js_sys::Math::random() * 9007199254740991.) as u64); }
    TOKEN.with(Clone::clone)
}
pub fn scoped_url(url: String) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let separator = if url.contains('?') { '&' } else { '?' };
        format!("{url}{separator}viewScope={}", view_scope())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        url
    }
}
pub fn layer_placement_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/placement", layer_url(origin, dataset, layer_id))
}

pub fn layer_transform_url(origin: &str, dataset: &str, layer_id: u64) -> String {
    format!("{}/transform", layer_url(origin, dataset, layer_id))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerVisibility {
    pub visible: bool,
}

pub fn annotation_roi_tables_url(origin: &str, dataset: &str) -> String {
    format!("{}/roi-tables", annotation_layers_url(origin, dataset))
}

pub fn annotation_roi_import_url(origin: &str, dataset: &str, name: &str) -> String {
    format!(
        "{}/{}",
        annotation_roi_tables_url(origin, dataset),
        encode_path(name)
    )
}

/// One image layer of a dataset's session and the transfer state of each of its channels.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerChannelSummary {
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
    pub source_revision: String,
    pub source_path: String,
    pub name: String,
    pub visible: bool,
    pub transform: newvolim_scene::LayerTransform,
    pub source_transform: newvolim_scene::LayerTransform,
    pub channels: Vec<ChannelSummary>,
    #[serde(default)]
    pub storage: Option<StorageBudget>,
}

impl LayerChannelSummary {
    pub fn canonical_placement(&self) -> RigidPlacement {
        let delta = std::array::from_fn(|d| {
            self.transform.translation[d] - self.source_transform.translation[d]
        });
        RigidPlacement::new([0., 0., 0., 1.], delta)
            .expect("valid source origin")
            .then(self.transform.placement)
            .expect("valid source placement")
    }
}
/// Raw plane chunks have source-local pixel addresses. They can be drawn directly only
/// when one primary image is the complete, unchanged reference grid. Comparison images
/// must be sampled through their physical calibration and placement by the server.
pub fn raw_plane_source_grid_eligible(layers: &[LayerChannelSummary]) -> bool {
    layers.len() == 1
        && layers[0].layer_id == 0
        && layers[0].instance_id == "primary"
        && layers[0].transform == layers[0].source_transform
        && layers[0].transform.placement.is_identity()
}

pub fn with_annotation_visibility(url: String, layers: &[MovieLayerState]) -> String {
    let layers = layers
        .iter()
        .filter(|l| l.kind == MovieLayerKind::Annotation)
        .collect::<Vec<_>>();
    let separator = if url.contains('?') { '&' } else { '?' };
    let query = serde_urlencoded::to_string([(
        "annotationVisibility",
        serde_json::to_string(&layers).expect("annotation visibility"),
    )])
    .expect("annotation query");
    format!("{url}{separator}{query}")
}
pub fn with_image_recipe(url: String, recipe: &TileDisplayRecipe) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    let query = serde_urlencoded::to_string([(
        "recipe",
        serde_json::to_string(recipe).expect("image recipe"),
    )])
    .expect("image recipe query");
    format!("{url}{separator}{query}")
}

/// What a layer's pyramid and chunking permit, decided by the server from metadata alone
/// (`newvolim_portable::render_budget::StorageBudget`). Shapes are Z, Y, X.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageBudget {
    pub levels: u32,
    pub pyramid: bool,
    pub dtype: String,
    pub level0_shape_zyx: [u64; 3],
    pub level0_chunk_zyx: [u64; 3],
    pub level0_chunk_bytes: u64,
    pub coarsest_shape_zyx: [u64; 3],
    pub coarsest_chunk_zyx: [u64; 3],
    pub finest_3d_level: Option<u32>,
    pub suggested_chunk_zyx: [u64; 3],
    #[serde(default)]
    pub three_d_error: Option<String>,
    #[serde(default)]
    pub three_d_warning: Option<String>,
    #[serde(default)]
    pub two_d_error: Option<String>,
}

impl StorageBudget {
    /// One line for the layer card: "no pyramid (1 level) · chunk 160×640×640 uint16, 131 MB".
    pub fn summary(&self) -> String {
        let pyramid = if self.pyramid {
            format!("pyramid, {} levels", self.levels)
        } else {
            "no pyramid (1 level)".to_owned()
        };
        let [z, y, x] = self.level0_chunk_zyx;
        format!(
            "{pyramid} · chunk {z}×{y}×{x} (z×y×x) {}, {:.1} MB",
            self.dtype,
            self.level0_chunk_bytes as f64 / 1e6
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSummary {
    pub source_index: usize,
    #[serde(default)]
    pub label: Option<String>,
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window_start: f64,
    pub window_end: f64,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

impl ChannelSummary {
    pub fn to_input(&self) -> ChannelStateInput {
        ChannelStateInput {
            enabled: self.enabled,
            color_srgb: self.color_srgb,
            window_start: self.window_start,
            window_end: self.window_end,
            opacity: self.opacity,
            inverted: self.inverted,
        }
    }
}

/// The editable part of a channel, as `POST /v1/datasets/{d}/channels` takes it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStateInput {
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window_start: f64,
    pub window_end: f64,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

/// Immutable metadata shared by every image pane bound to one source revision.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetImageDescriptor {
    pub dataset_id: String,
    pub source_revision: String,
    pub voxel_shape_xyz: [u32; 3],
    pub pyramid_shapes_xyz: Vec<[u32; 3]>,
    pub voxel_spacing_xyz: [f64; 3],
    pub spatial_units_xyz: [Option<String>; 3],
    pub timepoint_count: u32,
    pub layers: Vec<LayerChannelSummary>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TileDisplayRecipe {
    pub layers: Vec<TileLayerRecipe>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TileLayerRecipe {
    pub layer_id: u64,
    pub placement: Option<RigidPlacement>,
    pub source_revision: Option<String>,
    pub visible: bool,
    pub channels: Vec<TileChannelRecipe>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TileChannelRecipe {
    pub source_index: usize,
    pub state: ChannelStateInput,
}

impl TileDisplayRecipe {
    pub fn from_layers(
        layers: &[LayerChannelSummary],
        windows: &HashMap<(u64, usize), [f64; 2]>,
    ) -> Self {
        Self {
            layers: layers
                .iter()
                .map(|layer| TileLayerRecipe {
                    layer_id: layer.layer_id,
                    placement: Some(layer.canonical_placement()),
                    source_revision: Some(layer.source_revision.clone()),
                    visible: layer.visible,
                    channels: layer
                        .channels
                        .iter()
                        .map(|channel| {
                            let mut state = channel.to_input();
                            if let Some(window) =
                                windows.get(&(layer.layer_id, channel.source_index))
                            {
                                [state.window_start, state.window_end] = *window;
                            }
                            TileChannelRecipe {
                                source_index: channel.source_index,
                                state,
                            }
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// The source manifest deliberately lists hidden channels so toggling one does not require a
/// metadata round trip. Pixel I/O is different: only channels which contribute to this frame may
/// enter the desired chunk set. Keeping this predicate shared with drawing prevents a hidden
/// channel from being downloaded and then discarded.
pub fn raw_plane_channel_enabled(
    layers: &[LayerChannelSummary],
    layer_id: u64,
    source_index: u32,
) -> bool {
    layers
        .iter()
        .find(|layer| layer.layer_id == layer_id && layer.visible)
        .is_some_and(|layer| {
            layer
                .channels
                .iter()
                .any(|channel| channel.source_index as u32 == source_index && channel.enabled)
        })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelEdit {
    pub layer_id: u64,
    pub channel: usize,
    pub state: ChannelStateInput,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DatasetList {
    pub datasets: Vec<String>,
    #[serde(default)]
    pub sources: Vec<CatalogSource>,
    #[serde(default)]
    pub entries: Vec<DatasetListEntry>,
    #[serde(default, rename = "metadataKeys")]
    pub metadata_keys: Vec<ImageMetadataKeySummary>,
    #[serde(default)]
    pub plates: Vec<PlateListEntry>,
    #[serde(default, rename = "catalogRevision")]
    pub catalog_revision: u64,
    #[serde(default)]
    pub scan: CatalogScanStatus,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogScanMode {
    #[default]
    Incremental,
    FullAudit,
    Publication,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogScanStatus {
    pub catalog_revision: u64,
    pub running: bool,
    pub mode: CatalogScanMode,
    pub phase: String,
    pub started_at_ms: Option<u64>,
    pub completed_at_ms: Option<u64>,
    pub elapsed_ms: Option<u64>,
    pub datasets: usize,
    pub metadata_reused: usize,
    pub metadata_loaded: usize,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSource {
    pub id: String,
    pub display_name: String,
    pub kind: CatalogSourceKind,
    pub capabilities: CatalogSourceCapabilities,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogSourceKind {
    Local,
    S3,
    RemoteCatalog,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSourceCapabilities {
    pub refresh: bool,
    pub write_metadata: bool,
    #[serde(default)]
    pub organize: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DatasetListEntry {
    pub name: String,
    #[serde(default = "default_catalog_source_id", rename = "sourceId")]
    pub source_id: String,
    pub path: Vec<String>,
    #[serde(default, rename = "absolutePath")]
    pub absolute_path: Option<String>,
    /// For an overlay dataset: the image dataset it overlays.
    #[serde(default, rename = "overlayOf")]
    pub overlay_of: Option<String>,
    /// For an image dataset: the overlay datasets that point at it.
    #[serde(default)]
    pub overlays: Vec<String>,
    #[serde(default)]
    pub metadata: Option<DatasetCatalogMetadata>,
}

fn default_catalog_source_id() -> String {
    "datasets".to_owned()
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeatureManifest {
    pub labels: Vec<LabelSummary>,
    pub objects: Vec<ObjectSummary>,
    pub tables: Vec<MeasurementSummary>,
    pub segmentations: Vec<SegmentationSummary>,
    /// Tracking results, one per detections table.
    #[serde(default)]
    pub tracking: Vec<TrackingSummary>,
}

/// A tracking result over one object table (`LINEAGE_PLAN.md` items 5–11).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackingSummary {
    pub detections: String,
    pub label: Option<String>,
    pub track_label: Option<String>,
    pub track_column: String,
    pub time_column: Option<String>,
    pub elapsed_column: Option<String>,
    pub linker: Option<String>,
    pub tracks: usize,
    pub branching_tracks: usize,
    pub has_drift: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackEdge {
    pub track: u64,
    pub kind: u8,
}

/// Link kind names, as the tracker encodes them.
pub fn link_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "continue",
        1 => "divide",
        2 => "merge",
        3 => "gap",
        _ => "link",
    }
}

/// Track start/end reason names, as the tracker encodes them.
pub fn track_reason_name(reason: u8, start: bool) -> &'static str {
    match (reason, start) {
        (0, true) => "first frame",
        (0, false) => "last frame",
        (1, true) => "appeared",
        (1, false) => "disappeared",
        (2, _) => "frame gap",
        (3, true) => "division",
        (3, false) => "divides",
        (4, true) => "merge",
        (4, false) => "merges",
        _ => "?",
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetectionPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub t: u32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackDetail {
    pub track_id: u64,
    pub t_start: u32,
    pub t_end: u32,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub detections: Vec<DetectionPoint>,
    /// Display name (e.g. a cell name), when the tracks table declares one.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LineageTrack {
    pub track_id: u64,
    pub generation: i32,
    pub t_start: u32,
    pub t_end: u32,
    pub detections: usize,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LineageResponse {
    pub lineage_id: u64,
    pub root: u64,
    pub tracks: Vec<LineageTrack>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LineageComponent {
    pub root: u64,
    #[serde(default)]
    pub root_name: Option<String>,
    pub tracks: usize,
    pub branch_events: usize,
    #[serde(default)]
    pub division_events: usize,
    pub bubbles: usize,
    pub t_start: u32,
    pub t_end: u32,
    #[serde(default)]
    pub annotated_divisions: usize,
    #[serde(default)]
    pub both: usize,
    #[serde(default)]
    pub one: usize,
    #[serde(default)]
    pub neither: usize,
    #[serde(default)]
    pub uncertain: usize,
    #[serde(default)]
    pub properties: std::collections::BTreeMap<String, LineagePropertyValue>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    pub id: u64,
    pub row: usize,
    pub track_id: u64,
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrailSegment {
    pub track: u64,
    pub kind: Option<u8>,
    /// `[t, z, y, x]` in level-0 voxels.
    pub points: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrailsResponse {
    pub t: u32,
    pub total_tracks: usize,
    pub drift_applied: bool,
    pub segments: Vec<TrailSegment>,
    #[serde(default)]
    pub events: Vec<TrailEvent>,
}

/// A division (`kind` 1) or merge (`kind` 2) a trail passes through.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrailEvent {
    pub track: u64,
    pub kind: u8,
    /// `[t, z, y, x]` in level-0 voxels.
    pub at: [f64; 4],
}

/// The trails one slice pane draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneTrails {
    pub segments: Vec<TrailSegment>,
    pub events: Vec<TrailEvent>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeriesPoint {
    pub t: u32,
    pub elapsed: Option<f64>,
    pub value: Option<f64>,
    pub id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackSeries {
    pub track_id: u64,
    pub points: Vec<SeriesPoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BandBin {
    pub t: u32,
    pub count: usize,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BandResponse {
    pub tracks: usize,
    pub bins: Vec<BandBin>,
    pub lines: Vec<TrackSeries>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlateListEntry {
    pub id: String,
    #[serde(default = "default_catalog_source_id", rename = "sourceId")]
    pub source_id: String,
    pub name: String,
    pub path: Vec<String>,
    pub row_count: usize,
    pub column_count: usize,
    pub well_count: usize,
    pub maximum_field_count: Option<u64>,
    pub acquisition_count: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlateDetail {
    pub id: String,
    pub name: String,
    pub path: Vec<String>,
    pub rows: Vec<String>,
    pub columns: Vec<String>,
    pub wells: Vec<PlateWell>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlateWell {
    pub row: String,
    pub column: String,
    pub fields: Vec<PlateField>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlateField {
    pub path: String,
    pub dataset: Option<String>,
    pub tracking: Vec<PlateTrackingResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlateTrackingResult {
    pub dataset: String,
    pub objects: String,
    pub tracks: Option<u64>,
    pub detections: Option<u64>,
}

/// The colour the server gives label id `id` when the label has no colour table — and, for a
/// categorical column, the colour of that value — so a marker coloured by `track_id` and a
/// `labels/<layer>-tracks` pixel of the same track agree exactly. Must stay identical to
/// `hashed_color` in `newvolim-server`'s feature store.
pub fn hashed_color(id: u64) -> [u8; 3] {
    let mut x = id.wrapping_mul(0x9E3779B97F4A7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    [
        (80 + (x & 127)) as u8,
        (80 + ((x >> 8) & 127)) as u8,
        (80 + ((x >> 16) & 127)) as u8,
    ]
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentationSummary {
    pub name: String,
    pub label: Option<String>,
    pub objects: Option<String>,
    pub reviewable: bool,
    #[serde(default)]
    pub identity_column: Option<String>,
    #[serde(default)]
    pub label_identity: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: String,
    pub name: String,
    pub labels: bool,
    pub objects: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LabelSummary {
    pub name: String,
    pub shape_xyz: [u32; 3],
    pub levels: Vec<[u32; 3]>,
    pub has_color_table: bool,
    /// Extent of the label's `t` axis; 1 when it has none.
    #[serde(default = "one_timepoint")]
    pub timepoints: u32,
    /// The label declares a fragment -> segment map: ids shown are segment ids.
    #[serde(default)]
    pub has_segment_map: bool,
    /// The label declares a supervoxel region graph, so segments can be split.
    #[serde(default)]
    pub has_region_graph: bool,
    /// Typed stored/display identities and their available mappings.
    #[serde(default)]
    pub identity_graph: Option<ngff_label_map::IdentityGraphMetadata>,
    #[serde(default)]
    pub identity_generations:
        std::collections::BTreeMap<ngff_label_map::DomainId, ngff_label_map::Generation>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub name: String,
    pub count: usize,
    pub has_z: bool,
    pub columns: Vec<ObjectColumn>,
    pub identity_column: Option<String>,
    #[serde(default)]
    pub identity_domain: Option<ngff_label_map::DomainId>,
    /// Column whose value is each row's timepoint, when the table is timed.
    #[serde(default)]
    pub time_column: Option<String>,
    /// One past the largest timepoint, when the table is timed.
    #[serde(default)]
    pub timepoints: Option<u32>,
}

/// The numeric column that holds each object's voxel count, if the table has a conventional one
/// (`size`, `voxels`, `voxel_count`, `num_voxels`, `pixel_count`): 3D markers are sized by it.
pub fn default_size_column(summary: &ObjectSummary) -> Option<usize> {
    ["size", "voxels", "voxel_count", "num_voxels", "pixel_count"]
        .iter()
        .find_map(|wanted| {
            summary
                .columns
                .iter()
                .position(|column| column.numeric && column.name.eq_ignore_ascii_case(wanted))
        })
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeatureMetadata {
    pub label: String,
    pub unit: String,
    pub source: String,
    pub statistic: String,
    pub producer: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct FeatureSeries {
    pub column: String,
    pub lines: Vec<TrackSeries>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectColumn {
    #[serde(default)]
    pub feature: Option<FeatureMetadata>,
    pub name: String,
    pub numeric: bool,
    pub range: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MeasurementSummary {
    pub name: String,
    pub count: usize,
    pub region: Option<String>,
    pub columns: Vec<ObjectColumn>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub values: Vec<Option<f64>>,
    pub toggled: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectQueryResult {
    pub points: Vec<ObjectPoint>,
    pub total: usize,
    pub too_dense: bool,
    /// `points` is a deterministic, unbiased subset of the `total` matching objects.
    #[serde(default)]
    pub decimated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSummary {
    pub revision: u64,
    pub total: usize,
    pub toggled: usize,
    pub deleted: usize,
    pub reviewable: bool,
    pub recently_deleted: Vec<u64>,
    pub can_undo: bool,
    #[serde(default = "default_true")]
    pub total_known: bool,
    #[serde(default)]
    pub domain: Option<ngff_label_map::DomainId>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct GateDefinition {
    pub all: Vec<GateClause>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum GateClause {
    Range {
        range: RangeGate,
    },
    Polygon {
        polygon: PolygonGate,
    },
    /// Rows of one timepoint: the "current frame" scope.
    Frame {
        frame: FrameGate,
    },
    /// Rows whose whole track passes: a statistic of a column over each track.
    Track {
        track: TrackGate,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TrackGate {
    #[serde(default)]
    pub column: String,
    /// `mean`, `min`, `max`, `first`, `last`, `delta` or `length`.
    pub stat: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FrameGate {
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RangeGate {
    pub column: String,
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PolygonGate {
    pub x: String,
    pub y: String,
    pub vertices: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GatePlotKind {
    Histogram,
    Scatter,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatePlotRequest {
    pub kind: GatePlotKind,
    pub x: String,
    pub y: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x_range: Option<[f64; 2]>,
    pub bins: usize,
    pub gate: GateDefinition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GateReviewOperation {
    Replace,
    Include,
    Exclude,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateReviewMutation {
    pub expected_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_token: Option<String>,
    pub operation: GateReviewOperation,
}

#[derive(Clone, Debug, Serialize)]
pub struct GateEvaluateRequest {
    pub gate: GateDefinition,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateEvaluateResponse {
    pub matching: usize,
    pub changed_if_replaced: usize,
    pub gate_token: String,
    pub review_revision: u64,
    pub expires_in_seconds: u64,
    pub population: TypedPopulation,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedPopulation {
    pub domain: ngff_label_map::DomainId,
    pub generation: ngff_label_map::Generation,
    pub count: usize,
    pub token: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportPopulation {
    All,
    Toggled,
    Gated,
    Deleted,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub population: ExportPopulation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateDefinition>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistogramBin {
    pub min: f64,
    pub max: f64,
    pub count: usize,
    pub gated: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScatterPoint {
    pub id: u64,
    pub x: f64,
    pub y: f64,
    pub centroid: [f64; 3],
    pub toggled: bool,
    pub gated: bool,
    #[serde(default)]
    pub color_value: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GatePlotResponse {
    pub total: usize,
    pub matching: usize,
    pub missing: usize,
    #[serde(default)]
    pub mean: Option<f64>,
    pub x_range: [f64; 2],
    pub y_range: Option<[f64; 2]>,
    #[serde(default)]
    pub color_range: Option<[f64; 2]>,
    pub histogram: Vec<HistogramBin>,
    pub points: Vec<ScatterPoint>,
    pub density_size: Option<[usize; 2]>,
    pub density: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LabelInspection {
    /// The id as drawn (the segment id when the label has a segment map).
    pub id: u64,
    pub name: Option<String>,
    pub acronym: Option<String>,
    /// The stored fragment id, when a segment map translated it.
    #[serde(default)]
    pub fragment: Option<u64>,
    /// Revision of the fragment-to-segment map that produced `id`.
    #[serde(default)]
    pub segment_map_revision: Option<u64>,
    #[serde(default)]
    pub stored_entity: Option<ngff_label_map::EntityKey>,
    #[serde(default)]
    pub display_entity: Option<ngff_label_map::EntityKey>,
    #[serde(default)]
    pub related_entities: std::collections::BTreeMap<String, ngff_label_map::EntityKey>,
}

/// `GET .../labels/{label}/segment-map`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapStatus {
    pub present: bool,
    pub revision: u64,
    pub can_undo: bool,
    #[serde(default)]
    pub can_redo: bool,
    /// The label has a region graph, so split is available.
    #[serde(default)]
    pub region_graph: bool,
    pub fragments: usize,
    pub storage: String,
}

/// Response of a segment map merge or undo.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMapEditResponse {
    pub status: SegmentMapStatus,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMergeRequest {
    pub expected_revision: u64,
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentUndoRequest {
    pub expected_revision: u64,
}

/// `POST .../segment-map/split`; seeds are level-0 voxels `[z, y, x]`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentSplitRequest {
    pub expected_revision: u64,
    pub segment: Option<u64>,
    pub seeds_a: Vec<[u32; 3]>,
    pub seeds_b: Vec<[u32; 3]>,
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentSplitResponse {
    pub status: SegmentMapStatus,
    pub segment_a: u64,
    pub segment_b: u64,
    pub fragments_a: usize,
    pub fragments_b: usize,
    pub cut_edges: usize,
}

/// `POST .../segment-map/detach`: the fragment at level-0 voxel `point = [z, y, x]`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentDetachRequest {
    pub expected_revision: u64,
    pub point: [u32; 3],
    pub t: u32,
}

/// `GET .../segment-map/segments/{segment}`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentInfo {
    pub segment: u64,
    pub fragment_count: usize,
}

pub fn segment_map_url(origin: &str, dataset: &str, label: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/labels/{}/segment-map",
        encode_path(dataset),
        encode_path(label)
    )
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegionCount {
    pub id: u64,
    pub name: Option<String>,
    pub acronym: Option<String>,
    pub count: usize,
}

pub fn features_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/features", encode_path(dataset))
}
pub fn label_plane_tile_url(
    origin: &str,
    dataset: &str,
    label: &str,
    plane: OrthogonalPlane,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    generation: u64,
    outline: bool,
    selected: Option<u64>,
    selected_entity: Option<&ngff_label_map::EntityKey>,
    opacity: f64,
    z: u32,
    t: u32,
    measurement: Option<(&str, usize, [f64; 2])>,
    review: Option<(
        &str,
        bool,
        u64,
        Option<&GateDefinition>,
        Option<&GateDefinition>,
    )>,
    segment_map_revision: Option<u64>,
    color_domain: Option<&ngff_label_map::DomainId>,
    identity_generation: Option<&ngff_label_map::Generation>,
    fragments: bool,
) -> String {
    let (table, column, min, max) = measurement
        .map(|(table, column, [min, max])| {
            (Some(table.to_owned()), Some(column), Some(min), Some(max))
        })
        .unwrap_or((None, None, None, None));
    let (objects, toggled_only, review_revision, gate, highlight_gate) = review
        .map(|(objects, toggled_only, revision, gate, highlight_gate)| {
            (
                Some(objects.to_owned()),
                toggled_only,
                Some(revision),
                gate.and_then(|gate| serde_json::to_string(gate).ok()),
                highlight_gate.and_then(|gate| serde_json::to_string(gate).ok()),
            )
        })
        .unwrap_or((None, false, None, None, None));
    let query = serde_urlencoded::to_string(LabelTileQuery {
        v: generation,
        source_revision: None,
        label_revision: None,
        outline,
        selected,
        selected_entity: selected_entity.and_then(|value| serde_json::to_string(value).ok()),
        opacity: opacity as f32,
        z,
        t,
        table,
        column,
        min,
        max,
        objects,
        toggled_only,
        review_revision,
        segment_map_revision,
        color_domain: color_domain.cloned(),
        identity_generation: identity_generation
            .and_then(|value| serde_json::to_string(value).ok()),
        fragments,
        gate,
        highlight_gate,
    })
    .expect("label tile query contains only serializable scalar values");
    format!(
        "{origin}/v1/datasets/{}/labels/{}/tiles/{}/{level}/{z}/{tile_x}/{tile_y}?{query}",
        encode_path(dataset),
        encode_path(label),
        plane.route_token()
    )
}

pub fn raw_label_plane_tile_url(
    origin: &str,
    dataset: &str,
    label: &str,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    timepoint: u32,
    source_revision: &str,
    label_revision: u64,
    color_domain: Option<&ngff_label_map::DomainId>,
    identity_generation: Option<&str>,
) -> String {
    let mut query = vec![
        ("t", timepoint.to_string()),
        ("sourceRevision", source_revision.to_owned()),
        ("labelRevision", label_revision.to_string()),
    ];
    if let Some(domain) = color_domain {
        query.push(("colorDomain", domain.as_str().to_owned()));
    }
    if let Some(generation) = identity_generation {
        query.push(("identityGeneration", generation.to_owned()));
    }
    let query = serde_urlencoded::to_string(query).expect("raw label query is scalar");
    format!(
        "{origin}/v1/datasets/{}/labels/{}/raw/{}/{level}/{cut}/{tile_u}/{tile_v}?{query}",
        encode_path(dataset),
        encode_path(label),
        plane.route_token(),
    )
}
pub fn label_value_url(
    origin: &str,
    dataset: &str,
    label: &str,
    x: u32,
    y: u32,
    z: u32,
    t: u32,
) -> String {
    format!(
        "{origin}/v1/datasets/{}/labels/{}/value?x={x}&y={y}&z={z}&t={t}",
        encode_path(dataset),
        encode_path(label)
    )
}
pub fn objects_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    b: [f64; 6],
    toggled_only: bool,
    gate: Option<&GateDefinition>,
    t: Option<u32>,
) -> String {
    let query = serde_urlencoded::to_string(ObjectsQuery {
        x0: b[0],
        x1: b[1],
        y0: b[2],
        y1: b[3],
        z0: Some(b[4]),
        z1: Some(b[5]),
        max: newvolim_protocol::DEFAULT_OBJECT_LIMIT,
        toggled_only,
        gate: gate.and_then(|gate| serde_json::to_string(gate).ok()),
        include_values: gate.is_some(),
        t,
    })
    .expect("object query contains only serializable scalar values");
    format!(
        "{origin}/v1/datasets/{}/objects/{}?{query}",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_row_url(origin: &str, dataset: &str, objects: &str, row: usize) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/rows/{row}",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_item_url(origin: &str, dataset: &str, objects: &str, id: u64) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/items/{id}",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_review_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/review",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn label_review_url(origin: &str, dataset: &str, label: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/labels/{}/review",
        encode_path(dataset),
        encode_path(label)
    )
}
pub fn label_review_item_url(origin: &str, dataset: &str, label: &str, id: u64) -> String {
    format!("{}/{id}", label_review_url(origin, dataset, label))
}
pub fn object_gate_plot_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/gate/plot",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_gate_evaluate_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/gate/evaluate",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_export_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/export",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn object_review_from_gate_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/objects/{}/review/from-gate",
        encode_path(dataset),
        encode_path(objects)
    )
}
pub fn segmentation_url(origin: &str, dataset: &str, name: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/segmentations/{}",
        encode_path(dataset),
        encode_path(name)
    )
}
pub fn segmentation_trash_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/segmentations/trash",
        encode_path(dataset)
    )
}
pub fn segmentation_restore_url(origin: &str, dataset: &str, id: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/segmentations/trash/{}/restore",
        encode_path(dataset),
        encode_path(id)
    )
}
pub fn regions_url(origin: &str, dataset: &str, label: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/regions?label={}&objects={}",
        encode_path(dataset),
        encode_path(label),
        encode_path(objects)
    )
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderView {
    Volume,
    Orthogonal,
}

/// A frame request over the socket. `x`/`y`/`z` are the crosshair for an orthogonal request
/// (all three or none); a volume request must omit them.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameRequest {
    pub dataset: String,
    pub width: u32,
    pub height: u32,
    pub orbit_x: i32,
    pub orbit_y: i32,
    pub zoom: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_xyz: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<[f32; 4]>,
    pub request_id: u64,
    pub view: RenderView,
    #[serde(default)]
    pub render_intent: newvolim_protocol::VolumeRenderIntent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<u32>,
    pub slice_axis: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice_zooms: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub object_overlays: Vec<ObjectOverlayRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_label_overlays: Vec<SelectedLabel3dRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_scene: Option<SceneSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_overlays: Vec<ImageInstanceOverlays>,
}

/// A channel edit over the socket: the edit plus the dataset and a request id, flattened.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRequest {
    pub dataset: String,
    pub request_id: u64,
    #[serde(flatten)]
    pub edit: ChannelEdit,
}

/// Everything the socket sends back, discriminated by `type` (the server's `kind` field is
/// renamed on the wire). The samples in the tests below are copied from a live server.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SocketReply {
    #[serde(rename_all = "camelCase")]
    Channels {
        request_id: u64,
        dataset: String,
        layers: Vec<LayerChannelSummary>,
    },
    #[serde(rename_all = "camelCase")]
    Error {
        #[serde(default)]
        request_id: Option<u64>,
        status: u16,
        message: String,
        /// `"unrenderable"` when the dataset's storage rules the view out on every route.
        #[serde(default)]
        code: Option<String>,
    },
}

fn one_timepoint() -> u32 {
    1
}

/// Where the API is. An empty box means the page's own origin (the server's `--page-dir`
/// deployment); a `file:` or `tauri:` page has no usable origin and must name the server.
pub fn api_origin(
    location_protocol: &str,
    location_origin: &str,
    entered: &str,
) -> Result<String, String> {
    let raw = entered.trim();
    let candidate = if raw.is_empty() {
        if location_protocol == "http:" || location_protocol == "https:" {
            location_origin.to_owned()
        } else {
            return Err("this page has no HTTP origin; enter the server URL".into());
        }
    } else {
        raw.to_owned()
    };
    let (scheme, rest) = candidate
        .split_once("://")
        .ok_or_else(|| format!("{candidate:?} is not an http(s) URL"))?;
    if scheme != "http" && scheme != "https" {
        return Err("the server URL must use http: or https:".into());
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.contains('?') || host.contains('#') || host.contains('@') {
        return Err(format!("{candidate:?} has no plain host"));
    }
    Ok(format!("{scheme}://{host}"))
}

/// The frame socket for an origin: same host, `ws`/`wss`.
pub fn frames_socket_url(origin: &str) -> String {
    let host = origin.trim_end_matches('/');
    scoped_url(match host.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}/v1/frames"),
        None => format!("ws://{}/v1/frames", host.trim_start_matches("http://")),
    })
}

pub fn datasets_url(origin: &str) -> String {
    format!("{origin}/v1/datasets")
}

pub fn datasets_rescan_url(origin: &str, full: bool) -> String {
    format!(
        "{origin}/v1/datasets/rescan{}",
        if full { "?full=true" } else { "" }
    )
}

pub fn catalog_directories_url(origin: &str, source: &str) -> String {
    format!(
        "{origin}/v1/catalog/sources/{}/directories",
        encode_path(source)
    )
}

pub fn catalog_create_directory_url(origin: &str) -> String {
    format!("{origin}/v1/catalog/directories")
}

pub fn catalog_move_url(origin: &str) -> String {
    format!("{origin}/v1/catalog/move")
}

pub fn channels_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/channels", encode_path(dataset))
}

/// Other registered image groups in the current image's container (for example a well).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GroupImage {
    pub dataset_id: String,
    pub name: String,
    pub channels: Vec<String>,
    #[serde(default)]
    pub same_field: bool,
    #[serde(default)]
    pub default_enabled: bool,
}

pub fn image_group_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/image-group", encode_path(dataset))
}

pub fn dataset_image_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/image", encode_path(dataset))
}

pub fn dataset_metadata_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/metadata", encode_path(dataset))
}

pub fn datasets_metadata_url(origin: &str) -> String {
    format!("{origin}/v1/datasets/metadata")
}

pub fn datasets_metadata_refresh_url(origin: &str) -> String {
    format!("{origin}/v1/datasets/metadata/refresh")
}

pub fn xy_tile_url(
    origin: &str,
    dataset: &str,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    timepoint: u32,
    generation: u64,
    windows: &[(usize, [f64; 2])],
) -> String {
    let windows = windows
        .iter()
        .map(|(channel, [start, end])| format!("{channel}:{start}:{end}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{origin}/v1/datasets/{}/tiles/xy/{level}/{tile_x}/{tile_y}?render=scalar-v2&t={timepoint}&v={generation}&windows={windows}",
        encode_path(dataset)
    )
}

pub fn plane_tile_url(
    origin: &str,
    dataset: &str,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    tile_edge: u32,
    timepoint: u32,
    source_revision: &str,
    recipe: &TileDisplayRecipe,
) -> String {
    // Render semantics are part of the immutable HTTP cache key. Older releases
    // interpreted float/signed words as integers; never reuse their cached white tiles.
    let query = serde_urlencoded::to_string([
        ("render", "scalar-v2".to_owned()),
        ("t", timepoint.to_string()),
        ("edge", tile_edge.to_string()),
        ("revision", source_revision.to_owned()),
        (
            "recipe",
            serde_json::to_string(recipe).expect("tile display recipe serializes"),
        ),
    ])
    .expect("tile query serializes");
    scoped_url(format!(
        "{origin}/v1/datasets/{}/tiles/{}/{level}/{cut}/{tile_u}/{tile_v}?{query}",
        encode_path(dataset),
        plane.route_token()
    ))
}

/// Keep a source-aligned tile near one physical screen tile across zoom levels. At ordinary
/// pyramid scales 512px tiles minimize requests; once level zero is magnified, smaller tiles
/// prevent one request from reading and encoding a large off-screen area.
pub fn adaptive_plane_tile_edge(source_to_physical_scale: [f64; 2]) -> u32 {
    let scale = source_to_physical_scale
        .into_iter()
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(1.0_f64, f64::max);
    ((512.0 / scale).ceil().clamp(64.0, 512.0) as u32)
        .next_power_of_two()
        .min(512)
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSample {
    pub distance: f32,
    pub x: f32,
    pub y: f32,
    pub xyz: [f32; 3],
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileChannel {
    pub index: usize,
    pub values: Vec<f32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LineProfileResponse {
    pub level: u32,
    pub plane: OrthogonalPlane,
    pub cut: u32,
    pub z: u32,
    pub pixel_length: f64,
    pub physical_length: Option<f64>,
    pub physical_unit: Option<String>,
    pub samples: Vec<ProfileSample>,
    pub channels: Vec<ProfileChannel>,
}

/// Scale every profile channel independently so its largest finite intensity is one.
pub fn normalize_profile_channels(channels: &mut [ProfileChannel]) {
    for channel in channels {
        let maximum = channel
            .values
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .fold(f32::NEG_INFINITY, f32::max);
        if maximum.is_finite() && maximum > 0.0 {
            for value in &mut channel.values {
                *value /= maximum;
            }
        }
    }
}

pub fn plane_profile_url(
    origin: &str,
    dataset: &str,
    plane: OrthogonalPlane,
    level: u32,
    from: [f64; 2],
    to: [f64; 2],
    cut: f64,
    channels: &[usize],
) -> String {
    let channels = channels
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{origin}/v1/datasets/{}/profile/{}?level={level}&u0={}&v0={}&u1={}&v1={}&cut={cut}&channels={channels}",
        encode_path(dataset),
        plane.route_token(),
        from[0],
        from[1],
        to[0],
        to[1]
    )
}

/// Choose the coarsest pyramid level that still provides one source pixel per physical screen
/// pixel. If even level zero is undersampled, keep level zero and let the browser enlarge it.
pub fn xy_tile_level(
    shape0: [u32; 3],
    levels: &[[u32; 3]],
    physical_size: [u32; 2],
    zoom: f64,
) -> usize {
    plane_tile_level(
        OrthogonalPlane::Xy,
        shape0,
        levels,
        physical_size,
        zoom,
        [1.0; 3],
    )
}

pub fn plane_tile_level(
    plane: OrthogonalPlane,
    shape0: [u32; 3],
    levels: &[[u32; 3]],
    physical_size: [u32; 2],
    zoom: f64,
    spacing_xyz: [f64; 3],
) -> usize {
    let (h_axis, v_axis, _) = plane.axes();
    let projected_extent = [
        shape0[h_axis].max(1) as f64 * spacing_xyz[h_axis].max(f64::EPSILON),
        shape0[v_axis].max(1) as f64 * spacing_xyz[v_axis].max(f64::EPSILON),
    ];
    let physical_fit = (physical_size[0] as f64 / projected_extent[0])
        .min(physical_size[1] as f64 / projected_extent[1]);
    let required = [
        projected_extent[0] * physical_fit * zoom,
        projected_extent[1] * physical_fit * zoom,
    ];
    levels
        .iter()
        .enumerate()
        .filter(|(_, shape)| {
            shape[h_axis] as f64 >= required[0] && shape[v_axis] as f64 >= required[1]
        })
        .map(|(index, _)| index)
        .last()
        .unwrap_or(0)
}

pub fn layers_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/layers", encode_path(dataset))
}

pub fn layers_state_url(origin: &str, dataset: &str) -> String {
    format!("{}/state", layers_url(origin, dataset))
}

/// Scene-wide settings of a dataset's session: `GET`/`POST /v1/datasets/{d}/settings`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneSettings {
    /// See-through depth: a multiplier on the opacity reference, 1 by default, 0.05..=100.
    pub depth_scale: f32,
    pub timepoint: u32,
    pub timepoint_count: u32,
    #[serde(default)]
    pub time_selection_policy: TimeSelectionPolicy,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TimeSelectionPolicy {
    #[default]
    Nearest,
    HoldPrevious,
    ExactOrHide,
}

pub fn settings_url(origin: &str, dataset: &str) -> String {
    format!("{origin}/v1/datasets/{}/settings", encode_path(dataset))
}

/// The depth slider is logarithmic: position log10(0.05)..2 is scale 0.05..100.
pub fn depth_scale_from_slider(position: f32) -> f32 {
    10_f32.powf(position.clamp(0.05_f32.log10(), 2.0))
}

pub fn slider_from_depth_scale(scale: f32) -> f32 {
    scale.max(1e-6).log10().clamp(0.05_f32.log10(), 2.0)
}

/// A readable 1/2/5 scale-bar length near 100 screen pixels.
pub fn scale_bar_spec(
    pixels_per_voxel: f64,
    physical_per_voxel: f64,
    unit: Option<&str>,
) -> Option<(f64, String)> {
    if !pixels_per_voxel.is_finite()
        || pixels_per_voxel <= 0.0
        || !physical_per_voxel.is_finite()
        || physical_per_voxel <= 0.0
    {
        return None;
    }
    let target = 100.0 / pixels_per_voxel * physical_per_voxel;
    let power = 10_f64.powf(target.log10().floor());
    let normalized = target / power;
    let step = if normalized >= 5.0 {
        5.0
    } else if normalized >= 2.0 {
        2.0
    } else {
        1.0
    };
    let distance = step * power;
    let width = distance / physical_per_voxel * pixels_per_voxel;
    let normalized_unit = unit.unwrap_or("px").to_ascii_lowercase();
    let unit = match normalized_unit.as_str() {
        "micrometer" | "micrometre" | "um" | "µm" => "µm".to_owned(),
        "millimeter" | "millimetre" | "mm" => "mm".to_owned(),
        "nanometer" | "nanometre" | "nm" => "nm".to_owned(),
        other => other.to_owned(),
    };
    let value = if distance >= 100.0 {
        format!("{distance:.0}")
    } else if distance >= 10.0 {
        format!("{distance:.1}")
    } else {
        format!("{distance:.2}")
    };
    Some((width, format!("{value} {unit}")))
}

/// The client residency routes: the plan (including the fitted camera) and chunk words.
/// `levels` overrides the camera's level choice after a page-bound refusal.
pub fn scene_plan_url(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    orbit_x: i32,
    orbit_y: i32,
    zoom: f32,
    orientation: Option<[f32; 4]>,
    focus_xyz: Option<[f32; 3]>,
    excluded_channels: &[(u64, usize)],
    isosurfaces: &[(u64, usize, f32)],
    levels: Option<&[u32]>,
) -> String {
    let mut url = format!(
        "{origin}/v1/datasets/{}/portable/plan?width={width}&height={height}&orbitX={orbit_x}&orbitY={orbit_y}&zoom={zoom}",
        encode_path(dataset)
    );
    if let Some(levels) = levels {
        url.push_str("&levels=");
        url.push_str(
            &levels
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if !excluded_channels.is_empty() {
        url.push_str("&excludedChannels=");
        url.push_str(
            &excluded_channels
                .iter()
                .map(|(layer, channel)| format!("{layer}:{channel}"))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if !isosurfaces.is_empty() {
        url.push_str("&isosurfaces=");
        url.push_str(
            &isosurfaces
                .iter()
                .map(|(layer, channel, value)| format!("{layer}:{channel}:{value}"))
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(quaternion) = orientation {
        url.push_str("&orientation=");
        url.push_str(
            &quaternion
                .iter()
                .map(f32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(focus) = focus_xyz {
        url.push_str("&focusXyz=");
        url.push_str(
            &focus
                .iter()
                .map(f32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    url
}

pub fn source_plan_url(
    origin: &str,
    dataset: &str,
    width: u32,
    height: u32,
    levels: &[u32],
    timepoint: u32,
) -> String {
    format!(
        "{origin}/v1/datasets/{}/portable/source-plan?width={width}&height={height}&levels={}&timepoint={timepoint}",
        encode_path(dataset),
        levels
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// The 2D panes keep a continuous voxel-space focus; the 3D camera expects the same point as
/// a fraction of the reference layer's physical extent.
pub fn normalized_focus_xyz(focus: [f64; 3], shape: [u32; 3]) -> [f32; 3] {
    std::array::from_fn(|axis| (focus[axis] / f64::from(shape[axis].max(1))).clamp(0.0, 1.0) as f32)
}

/// Compose a pointer drag in the current camera's screen plane. XYZW unit quaternions keep
/// eye and up together, including through a vertical half-turn where a yaw/pitch camera locks.
pub fn drag_orientation(orientation: [f32; 4], dx: i32, dy: i32) -> [f32; 4] {
    let length = (dx as f32).hypot(dy as f32);
    if length == 0.0 {
        return orientation;
    }
    let half = length * 0.005;
    let sine = half.sin() / length;
    let delta = [-dy as f32 * sine, -dx as f32 * sine, 0.0, half.cos()];
    let [ax, ay, az, aw] = orientation;
    let [bx, by, bz, bw] = delta;
    let next = [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ];
    let reciprocal = 1.0
        / next
            .iter()
            .map(|component| component * component)
            .sum::<f32>()
            .sqrt();
    next.map(|component| component * reciprocal)
}

/// Roll the camera by `delta_radians` around its own optical axis. Post-multiplication applies
/// the Z rotation in camera-local coordinates, matching the local screen axes used by pointer
/// orbiting.
pub fn roll_orientation(orientation: [f32; 4], delta_radians: f32) -> [f32; 4] {
    if !delta_radians.is_finite() || delta_radians == 0.0 {
        return orientation;
    }
    let half = delta_radians * 0.5;
    let [ax, ay, az, aw] = orientation;
    let (sine, cosine) = half.sin_cos();
    let next = [
        ax * cosine + ay * sine,
        -ax * sine + ay * cosine,
        aw * sine + az * cosine,
        aw * cosine - az * sine,
    ];
    let norm = next
        .iter()
        .map(|component| component * component)
        .sum::<f32>()
        .sqrt();
    if norm > f32::EPSILON {
        next.map(|component| component / norm)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

pub fn scene_chunks_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/portable/chunks",
        encode_path(dataset)
    )
}

pub fn source_chunks_url(origin: &str, dataset: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/portable/source-chunks",
        encode_path(dataset)
    )
}

/// The body of a chunk request, as the server reads it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneChunksRequest {
    pub layer_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
    pub level: u32,
    pub source_index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timepoint: Option<u32>,
    pub chunks: Vec<[u32; 3]>,
}

/// Little-endian bytes to words; the server's binary routes are whole `u32`s.
pub fn words_from_le_bytes(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() % 4 != 0 {
        return Err(format!("{} bytes are not whole words", bytes.len()));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

/// The chunk route's reply: per chunk a word count then the words, in request order.
pub fn chunks_from_le_bytes(bytes: &[u8], expected: usize) -> Result<Vec<Vec<u32>>, String> {
    let words = words_from_le_bytes(bytes)?;
    let mut chunks = Vec::with_capacity(expected);
    let mut at = 0_usize;
    while chunks.len() < expected {
        let count = *words.get(at).ok_or("chunk reply ended before its count")? as usize;
        let end = at + 1 + count;
        let body = words
            .get(at + 1..end)
            .ok_or("chunk reply ended inside a chunk")?;
        chunks.push(body.to_vec());
        at = end;
    }
    if at != words.len() {
        return Err("chunk reply has trailing words".into());
    }
    Ok(chunks)
}

/// Dataset names are `[A-Za-z0-9_-]` by the server's registry; anything else is escaped so a
/// stray character cannot change the path.
fn encode_path(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `#rrggbb` for a colour input.
pub fn color_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_color_hex(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let channel = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_tiles_carry_the_segment_map_revision_as_cache_identity() {
        let url = |revision| {
            label_plane_tile_url(
                "http://h",
                "em",
                "frag",
                OrthogonalPlane::Xy,
                0,
                1,
                2,
                3,
                true,
                None,
                None,
                1.0,
                4,
                0,
                None,
                None,
                revision,
                None,
                None,
                revision == Some(9),
            )
        };
        assert!(url(Some(7)).contains("segmentMapRevision=7"));
        assert_ne!(url(Some(7)), url(Some(8)));
        assert!(!url(None).contains("segmentMapRevision"));
        assert!(url(Some(9)).contains("fragments=true"));
        assert!(!url(Some(7)).contains("fragments"));
        assert_eq!(
            segment_map_url("http://h", "em", "frag"),
            "http://h/v1/datasets/em/labels/frag/segment-map"
        );
    }

    #[test]
    fn raw_plane_requests_only_enabled_channels_of_visible_layers() {
        let mut layers: Vec<LayerChannelSummary> = serde_json::from_str(
            r#"[{"layerId":7,"instanceId":"primary","datasetId":"many","sourceRevision":"r1","sourcePath":"/many.zarr","name":"image","visible":true,"transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"channels":[{"sourceIndex":0,"enabled":false,"colorSrgb":[255,0,0],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0},{"sourceIndex":10,"enabled":true,"colorSrgb":[0,255,0],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0}]}]"#,
        )
        .unwrap();
        assert!(!raw_plane_channel_enabled(&layers, 7, 0));
        assert!(raw_plane_channel_enabled(&layers, 7, 10));
        assert!(!raw_plane_channel_enabled(&layers, 7, 9));

        layers[0].visible = false;
        assert!(!raw_plane_channel_enabled(&layers, 7, 10));
    }

    #[test]
    fn tile_level_tracks_physical_pixels_and_has_no_zoom_ceiling() {
        let shape: [u32; 3] = [66_048, 157_440, 1];
        let levels = (0..10)
            .map(|level| shape.map(|extent| extent.div_ceil(1 << level)))
            .collect::<Vec<_>>();
        assert_eq!(xy_tile_level(shape, &levels, [300, 200], 64.0), 3);
        assert_eq!(xy_tile_level(shape, &levels, [600, 400], 64.0), 2);
        assert_eq!(xy_tile_level(shape, &levels, [300, 200], 1_000.0), 0);

        let side_shape = [1_000, 1_000, 100];
        let side_levels = vec![[1_000, 1_000, 100], [500, 500, 100], [250, 250, 50]];
        assert_eq!(
            plane_tile_level(
                OrthogonalPlane::Xz,
                side_shape,
                &side_levels,
                [100, 100],
                1.0,
                [1.0, 1.0, 10.0],
            ),
            1
        );
    }

    #[test]
    fn frame_request_uses_the_servers_camel_case_keys() {
        let volume = serde_json::to_value(FrameRequest {
            focus_xyz: None,
            dataset: "demo".into(),
            width: 256,
            height: 192,
            orbit_x: 30,
            orbit_y: -20,
            zoom: 1.5,
            orientation: None,
            request_id: 7,
            view: RenderView::Volume,
            render_intent: newvolim_protocol::VolumeRenderIntent::Interactive,
            x: None,
            y: None,
            z: None,
            slice_axis: 2,
            slice_zooms: None,
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
        })
        .unwrap();
        assert_eq!(
            volume,
            serde_json::json!({"dataset":"demo","width":256,"height":192,"orbitX":30,"orbitY":-20,"zoom":1.5,"requestId":7,"view":"volume","renderIntent":"interactive","sliceAxis":2})
        );
        assert_eq!(
            serde_json::to_value(newvolim_protocol::VolumeRenderIntent::Final).unwrap(),
            serde_json::json!("final")
        );
        let orthogonal = serde_json::to_value(FrameRequest {
            focus_xyz: None,
            dataset: "demo".into(),
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: None,
            request_id: 8,
            view: RenderView::Orthogonal,
            render_intent: newvolim_protocol::VolumeRenderIntent::Settled,
            x: Some(1),
            y: Some(2),
            z: Some(3),
            slice_axis: 2,
            slice_zooms: Some([1.0, 2.0, 3.0]),
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
        })
        .unwrap();
        assert_eq!(orthogonal["view"], "orthogonal");
        assert_eq!(
            (
                orthogonal["x"].as_u64(),
                orthogonal["y"].as_u64(),
                orthogonal["z"].as_u64()
            ),
            (Some(1), Some(2), Some(3))
        );
        assert!(orthogonal.get("orbit_x").is_none());
        assert_eq!(orthogonal["sliceZooms"], serde_json::json!([1.0, 2.0, 3.0]));
        let mut volume_with_rotation = volume.clone();
        volume_with_rotation["orientation"] = serde_json::json!([0.0, 0.0, 0.0, 1.0]);
        let request = FrameRequest {
            focus_xyz: None,
            dataset: "demo".into(),
            width: 256,
            height: 192,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: Some([0.0, 0.0, 0.0, 1.0]),
            request_id: 9,
            view: RenderView::Volume,
            render_intent: newvolim_protocol::VolumeRenderIntent::Settled,
            x: None,
            y: None,
            z: None,
            slice_axis: 2,
            slice_zooms: None,
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap()["orientation"],
            volume_with_rotation["orientation"]
        );
        let focused = FrameRequest {
            focus_xyz: Some([0.25, 0.5, 0.75]),
            ..request
        };
        assert_eq!(
            serde_json::to_value(focused).unwrap()["focusXyz"],
            serde_json::json!([0.25, 0.5, 0.75])
        );
    }

    #[test]
    fn channel_request_flattens_the_edit_the_way_the_socket_reads_it() {
        let value = serde_json::to_value(ChannelRequest {
            dataset: "demo".into(),
            request_id: 3,
            edit: ChannelEdit {
                layer_id: 1,
                channel: 0,
                state: ChannelStateInput {
                    enabled: true,
                    color_srgb: [255, 0, 128],
                    window_start: 10.0,
                    window_end: 4000.0,
                    opacity: 0.5,
                    inverted: false,
                },
            },
        })
        .unwrap();
        assert_eq!(
            value,
            serde_json::json!({"dataset":"demo","requestId":3,"layerId":1,"channel":0,
                "state":{"enabled":true,"colorSrgb":[255,0,128],"windowStart":10.0,"windowEnd":4000.0,"opacity":0.5,"inverted":false}})
        );
    }

    /// Rendering frames are binary; JSON is limited to low-rate control replies.
    #[test]
    fn socket_replies_are_told_apart_by_type_as_the_server_sends_them() {
        let reply: SocketReply = serde_json::from_str(
            r#"{"type":"error","requestId":1,"status":500,"message":"Palace frame rendering failed: array metadata is missing"}"#,
        )
        .unwrap();
        assert!(matches!(
            reply,
            SocketReply::Error {
                request_id: Some(1),
                status: 500,
                code: None,
                ..
            }
        ));
        let reply: SocketReply = serde_json::from_str(
            r#"{"type":"error","requestId":3,"status":422,"message":"Cannot render 3D: no pyramid","code":"unrenderable"}"#,
        )
        .unwrap();
        assert!(
            matches!(reply, SocketReply::Error { status: 422, ref code, .. } if code.as_deref() == Some("unrenderable"))
        );
        let reply: SocketReply = serde_json::from_str(
            r#"{"type":"channels","requestId":6,"dataset":"demo","layers":[{"layerId":1,"instanceId":"peer","datasetId":"demo","sourceRevision":"rev1","sourcePath":"/fixture/demo.zarr","transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"name":"image","visible":true,"channels":[{"sourceIndex":0,"enabled":true,"colorSrgb":[1,2,3],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0}]}]}"#,
        )
        .unwrap();
        assert!(
            matches!(reply, SocketReply::Channels { ref layers, .. } if layers[0].channels[0].color_srgb == [1, 2, 3] && layers[0].storage.is_none())
        );
        // A layer's storage assessment, as the server serializes `StorageBudget`.
        let layer: LayerChannelSummary = serde_json::from_str(
            r#"{"layerId":1,"instanceId":"peer","datasetId":"demo","sourceRevision":"rev1","sourcePath":"/fixture/demo.zarr","transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"name":"image","visible":true,"channels":[],"storage":{"levels":1,"pyramid":false,"dtype":"uint16","dtypeBytes":2,"channels":1,"level0ShapeZyx":[1030,2387,1422],"level0ChunkZyx":[160,640,640],"level0ChunkBytes":131072000,"coarsestShapeZyx":[1030,2387,1422],"coarsestChunkZyx":[160,640,640],"coarsestChunkBytes":131072000,"coarsestLevelBytes":6992381320,"finest3dLevel":null,"overview3d":false,"fitView2dDecodeBytes":6291456000,"suggestedChunkZyx":[64,128,128],"threeDError":"Cannot render 3D: …","threeDWarning":null,"twoDError":null}}"#,
        )
        .unwrap();
        let storage = layer.storage.unwrap();
        assert_eq!(storage.finest_3d_level, None);
        assert!(storage.three_d_error.is_some());
        assert_eq!(
            storage.summary(),
            "no pyramid (1 level) · chunk 160×640×640 (z×y×x) uint16, 131.1 MB"
        );
        // The old guess, `kind`, is rejected rather than silently matched.
        assert!(serde_json::from_str::<SocketReply>(
            r#"{"kind":"error","status":400,"message":"bad"}"#
        )
        .is_err());
    }

    #[test]
    fn api_origin_defaults_to_the_pages_origin_only_over_http() {
        assert_eq!(
            api_origin("http:", "http://host:9876", "").unwrap(),
            "http://host:9876"
        );
        assert_eq!(
            api_origin("https:", "https://host", "  "),
            Ok("https://host".into())
        );
        assert!(api_origin("file:", "null", "").is_err());
        assert!(api_origin("tauri:", "tauri://localhost", "").is_err());
        assert_eq!(
            api_origin("file:", "null", "http://gpu-box:9876/").unwrap(),
            "http://gpu-box:9876"
        );
        assert_eq!(
            api_origin("http:", "http://a", "https://b/v1/datasets").unwrap(),
            "https://b"
        );
        assert!(api_origin("http:", "http://a", "ws://b").is_err());
        assert!(api_origin("http:", "http://a", "b:9876").is_err());
    }

    #[test]
    fn urls_follow_the_servers_routes() {
        assert_eq!(
            annotation_layers_url("http://h", "demo"),
            "http://h/v1/datasets/demo/annotations"
        );
        assert_eq!(
            annotation_layer_url("http://h", "demo", 4),
            "http://h/v1/datasets/demo/annotations/4"
        );
        assert!(annotation_projection_url(
            "http://h",
            "demo",
            20,
            10,
            1.0,
            [0.0, 0.0, 0.0, 1.0],
            Some([0.25, 0.5, 0.75]),
        )
        .ends_with("focusXyz=0.25,0.5,0.75"));
        assert_eq!(
            layer_visibility_url("http://h", "demo", 3),
            "http://h/v1/datasets/demo/layers/3/visibility"
        );
        assert!(
            object_markers_url("http://h", "demo", &[], &[], 1000, 2).starts_with(
                "http://h/v1/datasets/demo/objects-3d?render=markers-v6&budget=1000&v=2&overlays="
            )
        );
        assert_eq!(frames_socket_url("http://h:1"), "ws://h:1/v1/frames");
        assert_eq!(frames_socket_url("https://h"), "wss://h/v1/frames");
        assert_eq!(
            jobs_socket_url("https://h"),
            "wss://h/v1/jobs/notifications"
        );
        assert_eq!(datasets_url("http://h"), "http://h/v1/datasets");
        assert_eq!(
            channels_url("http://h", "demo"),
            "http://h/v1/datasets/demo/channels"
        );
        assert_eq!(
            layers_url("http://h", "a/b"),
            "http://h/v1/datasets/a%2Fb/layers"
        );
    }

    #[test]
    fn residency_routes_and_binary_replies_follow_the_server() {
        assert_eq!(
            scene_plan_url(
                "http://h",
                "d",
                4,
                3,
                1,
                -2,
                1.5,
                None,
                None,
                &[],
                &[],
                None
            ),
            "http://h/v1/datasets/d/portable/plan?width=4&height=3&orbitX=1&orbitY=-2&zoom=1.5"
        );
        assert!(scene_plan_url(
            "http://h",
            "d",
            4,
            3,
            0,
            0,
            1.0,
            None,
            None,
            &[],
            &[],
            Some(&[2, 1])
        )
        .ends_with("&levels=2,1"));
        assert!(scene_plan_url(
            "http://h",
            "d",
            4,
            3,
            0,
            0,
            1.0,
            Some([0.0, 0.0, 0.0, 1.0]),
            None,
            &[],
            &[],
            None
        )
        .ends_with("&orientation=0,0,0,1"));
        assert!(scene_plan_url(
            "http://h",
            "d",
            4,
            3,
            0,
            0,
            1.0,
            None,
            Some([0.25, 0.5, 0.75]),
            &[],
            &[],
            None
        )
        .ends_with("&focusXyz=0.25,0.5,0.75"));
        assert!(scene_plan_url(
            "http://h",
            "d",
            4,
            3,
            0,
            0,
            1.0,
            None,
            None,
            &[(7, 2), (9, 0)],
            &[],
            None
        )
        .ends_with("&excludedChannels=7:2,9:0"));
        assert_eq!(
            normalized_focus_xyz([50.5, 25.5, 7.5], [100, 100, 30]),
            [0.505, 0.255, 0.25]
        );
        assert_eq!(
            scene_chunks_url("http://h", "d"),
            "http://h/v1/datasets/d/portable/chunks"
        );
        assert_eq!(
            plane_profile_url(
                "http://h",
                "a b",
                OrthogonalPlane::Yz,
                3,
                [1.5, 2.0],
                [8.0, 9.5],
                4.0,
                &[0, 2],
            ),
            "http://h/v1/datasets/a%20b/profile/yz?level=3&u0=1.5&v0=2&u1=8&v1=9.5&cut=4&channels=0,2"
        );
        assert_eq!(
            plane_tile_url(
                "http://h",
                "a b",
                OrthogonalPlane::Xz,
                2,
                7,
                3,
                4,
                128,
                0,
                "rev 9",
                &TileDisplayRecipe { layers: Vec::new() },
            ),
            "http://h/v1/datasets/a%20b/tiles/xz/2/7/3/4?render=scalar-v2&t=0&edge=128&revision=rev+9&recipe=%7B%22layers%22%3A%5B%5D%7D"
        );
        assert_eq!(adaptive_plane_tile_edge([0.5, 1.0]), 512);
        assert_eq!(adaptive_plane_tile_edge([1.1, 1.0]), 512);
        assert_eq!(adaptive_plane_tile_edge([2.0, 1.0]), 256);
        assert_eq!(adaptive_plane_tile_edge([4.25, 3.0]), 128);
        assert_eq!(adaptive_plane_tile_edge([20.0, 10.0]), 64);
        let body = serde_json::to_value(SceneChunksRequest {
            source_key: None,
            layer_id: 1,
            level: 2,
            source_index: 0,
            timepoint: None,
            chunks: vec![[0, 0, 5]],
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"layerId":1,"level":2,"sourceIndex":0,"chunks":[[0,0,5]]})
        );
        let mut bytes = Vec::new();
        for words in [[2_u32, 7, 9].as_slice(), [1, 4].as_slice()] {
            for w in words {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
        }
        assert_eq!(
            chunks_from_le_bytes(&bytes, 2).unwrap(),
            vec![vec![7, 9], vec![4]]
        );
        assert!(chunks_from_le_bytes(&bytes, 3).is_err());
        assert!(chunks_from_le_bytes(&bytes[..7], 1).is_err());

        let mut native = b"RZC1\x02\0\0\0\x02\0\0\0".to_vec();
        native.extend_from_slice(&2_u32.to_le_bytes());
        native.extend_from_slice(&7_u16.to_le_bytes());
        native.extend_from_slice(&500_u16.to_le_bytes());
        native.extend_from_slice(&1_u32.to_le_bytes());
        native.extend_from_slice(&9_u16.to_le_bytes());
        assert_eq!(
            source_chunks_from_le_bytes(&native, 2).unwrap(),
            vec![
                SourceChunkValues::U16(vec![7, 500]),
                SourceChunkValues::U16(vec![9])
            ]
        );
        assert!(source_chunks_from_le_bytes(&native, 1).is_err());
        assert!(source_chunks_from_le_bytes(&native[..native.len() - 1], 2).is_err());
    }

    #[test]
    fn drag_orientation_composes_camera_local_rotations_without_a_pitch_limit() {
        let identity = [0.0, 0.0, 0.0, 1.0];
        let right_then_down = drag_orientation(drag_orientation(identity, 120, 0), 0, 120);
        let down_then_right = drag_orientation(drag_orientation(identity, 0, 120), 120, 0);
        assert_ne!(right_then_down, down_then_right, "drag order must compose");
        let flipped = drag_orientation(identity, 0, 314);
        assert!(
            flipped[0].abs() > 0.99 && flipped[3].abs() < 0.01,
            "vertical half-turn is admitted"
        );
        let mut orientation = identity;
        for _ in 0..10_000 {
            orientation = drag_orientation(orientation, 1, 1);
        }
        let norm: f32 = orientation.iter().map(|value| value * value).sum();
        assert!(
            (norm - 1.0).abs() < 1e-5,
            "drag rotation must stay unit length"
        );
    }

    #[test]
    fn camera_roll_composes_around_local_optical_axis_and_stays_normalized() {
        let identity = [0.0, 0.0, 0.0, 1.0];
        let quarter = roll_orientation(identity, std::f32::consts::FRAC_PI_2);
        assert!((quarter[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((quarter[3] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        let orbit = drag_orientation(identity, 80, -35);
        let rolled_orbit = roll_orientation(orbit, 0.7);
        assert_ne!(rolled_orbit, roll_orientation(identity, 0.7));
        let norm: f32 = rolled_orbit.iter().map(|value| value * value).sum();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn settings_are_camel_case_and_the_depth_slider_is_logarithmic() {
        assert_eq!(
            settings_url("http://h", "d"),
            "http://h/v1/datasets/d/settings"
        );
        assert_eq!(
            serde_json::to_value(SceneSettings {
                depth_scale: 2.5,
                timepoint: 3,
                timepoint_count: 8,
                time_selection_policy: TimeSelectionPolicy::HoldPrevious,
            })
            .unwrap(),
            serde_json::json!({"depthScale": 2.5, "timepoint": 3, "timepointCount": 8, "timeSelectionPolicy":"holdPrevious"})
        );
        assert!((depth_scale_from_slider(0.0) - 1.0).abs() < 1e-6);
        assert!((depth_scale_from_slider(1.0) - 10.0).abs() < 1e-5);
        assert!((depth_scale_from_slider(-1.0) - 0.1).abs() < 1e-6);
        assert!((depth_scale_from_slider(-2.0) - 0.05).abs() < 1e-6);
        assert!((slider_from_depth_scale(0.05) - 0.05_f32.log10()).abs() < 1e-6);
        assert!((slider_from_depth_scale(depth_scale_from_slider(0.3)) - 0.3).abs() < 1e-5);
        assert!((depth_scale_from_slider(2.0) - 100.0).abs() < 1e-4);
        assert_eq!(slider_from_depth_scale(100.0), 2.0);
        assert_eq!(
            slider_from_depth_scale(1000.0),
            2.0,
            "clamped into the slider"
        );
    }

    #[test]
    fn scale_bar_uses_calibrated_nice_lengths() {
        assert_eq!(
            scale_bar_spec(2.0, 0.5, Some("micrometer")),
            Some((80.0, "20.0 µm".into()))
        );
        assert_eq!(
            scale_bar_spec(1.0, 1.0, None),
            Some((100.0, "100 px".into()))
        );
        assert_eq!(scale_bar_spec(0.0, 1.0, Some("mm")), None);
    }

    #[test]
    fn colours_round_trip_through_hex() {
        assert_eq!(color_hex([255, 0, 16]), "#ff0010");
        assert_eq!(parse_color_hex("#FF0010"), Some([255, 0, 16]));
        assert_eq!(parse_color_hex("ff0010"), None);
        assert_eq!(parse_color_hex("#ff00"), None);
    }

    #[test]
    fn profile_normalization_uses_each_channels_own_maximum() {
        let mut channels = vec![
            ProfileChannel {
                index: 0,
                values: vec![0.0, 5.0, 10.0],
            },
            ProfileChannel {
                index: 1,
                values: vec![2.0, 4.0, 8.0],
            },
        ];
        normalize_profile_channels(&mut channels);
        assert_eq!(channels[0].values, vec![0.0, 0.5, 1.0]);
        assert_eq!(channels[1].values, vec![0.25, 0.5, 1.0]);
    }
}

pub fn tracking_base(origin: &str, dataset: &str, objects: &str) -> String {
    format!(
        "{origin}/v1/datasets/{}/tracking/{}",
        encode_path(dataset),
        encode_path(objects)
    )
}

pub fn tracking_track_url(origin: &str, dataset: &str, objects: &str, track: u64) -> String {
    format!("{}/tracks/{track}", tracking_base(origin, dataset, objects))
}

pub fn tracking_annotations_url(origin: &str, dataset: &str, objects: &str) -> String {
    format!("{}/annotations", tracking_base(origin, dataset, objects))
}

pub fn tracking_lineage_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    track: u64,
    up: Option<u32>,
    down: Option<u32>,
) -> String {
    let mut query = Vec::new();
    if let Some(up) = up {
        query.push(format!("up={up}"));
    }
    if let Some(down) = down {
        query.push(format!("down={down}"));
    }
    format!(
        "{}/lineage/{track}?{}",
        tracking_base(origin, dataset, objects),
        query.join("&")
    )
}

pub fn tracking_overview_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    min_branches: usize,
    bubbles: bool,
    bubble_frames: u32,
) -> String {
    format!(
        "{}/overview?minBranches={min_branches}&bubbles={bubbles}&bubbleFrames={bubble_frames}&limit=2000",
        tracking_base(origin, dataset, objects)
    )
}

pub fn tracking_resolve_url(origin: &str, dataset: &str, objects: &str, id: u64) -> String {
    format!("{}/resolve/{id}", tracking_base(origin, dataset, objects))
}

#[allow(clippy::too_many_arguments)]
pub fn tracking_trails_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    t: u32,
    back: u32,
    forward: u32,
    bounds: [f64; 6],
    drift: bool,
    tracks: Option<&[u64]>,
    any_time: bool,
    max: u32,
) -> String {
    let mut url = format!(
        "{}/trails?t={t}&back={back}&forward={forward}&x0={}&x1={}&y0={}&y1={}&z0={}&z1={}&drift={drift}&max={max}",
        tracking_base(origin, dataset, objects),
        bounds[0],
        bounds[1],
        bounds[2],
        bounds[3],
        bounds[4],
        bounds[5]
    );
    if any_time {
        url.push_str("&anyTime=true");
    }
    if let Some(tracks) = tracks {
        url.push_str("&tracks=");
        url.push_str(
            &tracks
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    url
}

pub fn tracking_series_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    tracks: &[u64],
    column: &str,
) -> String {
    let query = serde_urlencoded::to_string([
        (
            "tracks",
            tracks
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ),
        ("column", column.to_owned()),
    ])
    .expect("series query serializes");
    format!("{}/series?{query}", tracking_base(origin, dataset, objects))
}

pub fn tracking_band_url(
    origin: &str,
    dataset: &str,
    objects: &str,
    column: &str,
    t: u32,
    bounds: [f64; 6],
    gate: Option<&GateDefinition>,
) -> String {
    let mut pairs = vec![
        ("column".to_owned(), column.to_owned()),
        ("t".to_owned(), t.to_string()),
        ("x0".to_owned(), bounds[0].to_string()),
        ("x1".to_owned(), bounds[1].to_string()),
        ("y0".to_owned(), bounds[2].to_string()),
        ("y1".to_owned(), bounds[3].to_string()),
        ("z0".to_owned(), bounds[4].to_string()),
        ("z1".to_owned(), bounds[5].to_string()),
        ("lines".to_owned(), "60".to_owned()),
    ];
    if let Some(gate) = gate.and_then(|gate| serde_json::to_string(gate).ok()) {
        pairs.push(("gate".to_owned(), gate));
    }
    let query = serde_urlencoded::to_string(pairs).expect("band query serializes");
    format!("{}/band?{query}", tracking_base(origin, dataset, objects))
}

pub fn plates_url(origin: &str) -> String {
    format!("{origin}/v1/plates")
}

pub fn plate_url(origin: &str, id: &str) -> String {
    format!("{origin}/v1/plates/{}", encode_path(id))
}

pub fn dataset_thumbnail_url(origin: &str, dataset: &str, side: u32) -> String {
    format!(
        "{origin}/v1/datasets/{}/thumbnail?side={side}",
        encode_path(dataset)
    )
}

#[cfg(test)]
mod tracking_tests {
    use super::*;

    #[test]
    fn hashed_colours_match_the_server_label_palette() {
        assert_eq!(hashed_color(42), [185, 162, 187]);
        assert_eq!(hashed_color(16_777_217), [110, 110, 105]);
    }

    #[test]
    fn tracking_urls_encode_their_queries() {
        let url = tracking_trails_url(
            "o",
            "d s",
            "cells",
            3,
            5,
            0,
            [0.0, 1.0, 2.0, 3.0, -1.0, 1.0],
            true,
            Some(&[7, 9]),
            true,
            10_000,
        );
        assert!(url.starts_with("o/v1/datasets/d%20s/tracking/cells/trails?t=3&back=5"));
        assert!(url.ends_with("&max=10000&anyTime=true&tracks=7,9"));
        let band = tracking_band_url("o", "d", "cells", "mean x", 2, [0.0; 6], None);
        assert!(band.contains("column=mean+x"));
        let gate: GateClause =
            serde_json::from_str(r#"{"track":{"column":"s","stat":"delta","min":0,"max":1}}"#)
                .unwrap();
        assert!(matches!(gate, GateClause::Track { .. }));
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;

    #[test]
    fn dataset_entries_read_the_server_overlay_fields() {
        let entry: DatasetListEntry = serde_json::from_str(
            r#"{"name":"o","path":["r","o"],"overlayOf":"img","overlays":[]}"#,
        )
        .unwrap();
        assert_eq!(entry.overlay_of.as_deref(), Some("img"));
        let image: DatasetListEntry =
            serde_json::from_str(r#"{"name":"img","path":["img"],"overlays":["o"]}"#).unwrap();
        assert_eq!(image.overlays, ["o"]);
    }
    #[test]
    fn physical_object_urls_encode_nested_dataset_names() {
        assert_eq!(
            physical_objects_url("http://localhost:9876/", "ahlgren/pancreas left?#"),
            "http://localhost:9876/v1/datasets/ahlgren%2Fpancreas%20left%3F%23/physical-objects"
        );
    }
}

#[cfg(test)]
mod calibrated_plane_dispatch_tests {
    use super::*;
    fn layer(id: u64, instance: &str, scale: [f64; 3], origin: [f64; 3]) -> LayerChannelSummary {
        serde_json::from_value(serde_json::json!({
            "layerId": id, "instanceId": instance, "datasetId": instance,
            "sourceRevision": "r1", "sourcePath": "/fixture", "name": instance,
            "visible": true, "transform": {"scale": scale, "translation": origin},
            "sourceTransform": {"scale": scale, "translation": origin}, "channels": []
        }))
        .unwrap()
    }
    #[test]
    fn raw_dispatch_rejects_different_grid_rotation_and_translation() {
        let reference = layer(0, "primary", [40.; 3], [-7600., -1120., -494.4132368604092]);
        let mut moving = layer(
            1,
            "moving",
            [39.445506993, 39.393887122, 40.],
            [2090.611870629, 1142.42272655, -2560.],
        );
        moving.transform.placement = RigidPlacement::new(
            [0., 0., -0.8401049604669293, 0.542423870602003],
            [1888.6253286684203, 32494.650845240536, 3265.586763139591],
        )
        .unwrap();
        assert!(raw_plane_source_grid_eligible(std::slice::from_ref(
            &reference
        )));
        assert!(!raw_plane_source_grid_eligible(&[
            reference.clone(),
            moving.clone()
        ]));
        let source = [116.895, 150.974, 85.];
        let root = reference
            .transform
            .world_to_voxel(moving.transform.voxel_to_world(source));
        let sampled = moving
            .transform
            .world_to_voxel(reference.transform.voxel_to_world(root));
        for axis in 0..3 {
            assert!((sampled[axis] - source[axis]).abs() < 1e-9);
        }
        // The previous raw path stretched 588x619x192 into 866x785x225 and ignored pose.
        let source_shape = [588., 619., 192.];
        let root_shape = [866., 785., 225.];
        assert!(
            (0..3).any(|d| (root[d] * source_shape[d] / root_shape[d] - source[d]).abs() > 100.)
        );
        moving.layer_id = 0;
        moving.instance_id = "primary".into();
        assert!(!raw_plane_source_grid_eligible(&[moving]));
    }
    #[test]
    fn raw_dispatch_rejects_legacy_origin_edits_and_hidden_peers() {
        let mut primary = layer(0, "primary", [1., 2., 3.], [10., 20., 30.]);
        primary.transform.translation[0] += 5.;
        assert!(!raw_plane_source_grid_eligible(&[primary.clone()]));
        primary.transform = primary.source_transform;
        let mut peer = layer(1, "peer", [1.; 3], [0.; 3]);
        peer.visible = false;
        assert!(!raw_plane_source_grid_eligible(&[primary, peer]));
    }
}
