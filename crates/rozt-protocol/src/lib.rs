//! Shared wire contracts used by both the ROZT server and browser.
//!
//! Query types live here so Rust checks both ends of a request. All public query contracts reject
//! unknown fields: a spelling mismatch must become a visible HTTP 400 rather than silently
//! disabling a filter.

mod annotations;

/// Most image instances one view (comparison) restores and renders. Whole-organ views place one
/// instance per piece (76-82 for the OPT specimens).
pub const MAX_IMAGE_INSTANCES: usize = 256;
/// Most image channels enabled at once across all instances; the native 3D raycaster composes
/// every enabled channel in one pass (palace `MAX_RAYCAST_CHANNELS`, whose per-ray state is one
/// bit per channel; each sample visits only the channels whose sources the ray reaches).
pub const MAX_ENABLED_IMAGE_CHANNELS: usize = 256;
mod common;
mod coordinates;
mod jobs;
mod labels;
mod objects;
pub mod properties;
mod render;
mod sam;
mod sources;
mod tracking;

pub use labels::label_map;

pub use annotations::contracts::{AnnotationSemantic, Box3dData};
pub use annotations::landmarks::{
    LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData, LandmarkPosition,
    LandmarkSurfacePickRequest, LandmarkSurfacePickResponse, LandmarkSurfaceTarget,
};
pub use annotations::trace_graph::{
    TraceAlgorithmRecord, TraceGraphData, TraceGraphEdge, TraceGraphNode,
};
pub use common::annotation::{
    AnnotationSaveReport, AnnotationSaveTarget, AnnotationSceneQuery, RoiSaveReport,
    RoiTableSummary,
};
pub use common::annotation_layer::{
    AnnotationLayerCreateRequest, AnnotationLayerKind, AnnotationPropertyPatchRequest,
    AnnotationPropertyPatchResponse,
};
pub use common::auth::{AccessClass, AuthSession, LoginRequest, OperationPolicy, ViewSessionId};
pub use common::problem::{
    ApiProblem, NoParameters, QueryValueV1, REVISION_CONFLICT_PROBLEM_CODE,
    UNRENDERABLE_PROBLEM_CODE,
};
pub use common::view::{
    AnalysisView, Bookmark, BookmarkCreate, BookmarkSummary, BookmarkUpdate, FittingViewState,
    ImageChannelDisplayState, ImageInstanceAddRequest, ImageInstanceDisplayState,
    ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit, ImageInstancePlacementEdit,
    ImageInstanceTransformEdit, LinkEncoding, LinkSetViewState, LinkStyle, PaneSlotConfig,
    PaneSlotContent, PersistedUiCapability, PlaneBookmark, PlaneSlab, SavedChannelWindow,
    SavedGateClause, SavedGateDefinition, SavedGatePlot, SavedImageInstance, ShareCurrentView,
    ShareLink, SharedView, SharedViewSummary, SlabAnchor, SlabReduction, ViewApplyReport,
    ViewerSnapshot, WorkspaceView, MAX_PLANE_SLAB_SLICES, VIEWER_SNAPSHOT_VERSION,
};
pub use coordinates::axis::{Axis3, Xyz, Zyx};
pub use coordinates::bspline::{
    bspline_basis, bspline_weights, BSplineDisplacementV1, BSplineEdit, BSplineFoldViolation,
    BSplineLevel, ControlGrid, KnotIndex, LayerDeformation, LayerDeformationEdit,
    LayerDeformationExport, LayerDeformationsResponse, SavedLayerDeformation,
    BSPLINE_DISPLACEMENT_V1, BSPLINE_ENCODED_GRID_MIN_VALUES, BSPLINE_ENCODED_GRID_READER_VERSION,
    BSPLINE_GRID_ENCODING_F32, BSPLINE_GRID_ENCODING_F64, BSPLINE_LEVELS_READER_VERSION,
    BSPLINE_MAX_CONTROL_POINTS, BSPLINE_MAX_GRIDS, BSPLINE_MAX_JACOBIAN_ENTRY,
    BSPLINE_MAX_KNOTS_PER_AXIS, BSPLINE_MAX_TOTAL_CONTROL_POINTS, BSPLINE_READER_VERSION,
    IDENTITY_DISPLACEMENT_UM,
};
pub use coordinates::placement::{ImageAnnotationOwner, ImageInstanceOverlays, RigidPlacement};
pub use coordinates::plane::{OrthogonalPlane, PerPlane, PlaneFrame, SamPlane};
pub use jobs::definition::{
    BuildCollectionJob, BuildPyramidJob, BuiltinJobDefinition, CellposeJob, ConvertOmeZarrJob,
    InspectDatasetJob, InspectDatasetProcessJob, JobDefinition, LegacyTrainSam2DecoderJob,
    MeasureLabelsJob, RegisterMergeJob, RenderMovieJob, SamWholeImageJob, StardistJob,
    TrainSamDecoderJob,
};
pub use jobs::launch::{
    AxisName, ChannelRequirement, CleanupContract, CompatibilityIssue, CompatibleJobDefinition,
    CompatibleJobDefinitions, CompatibleJobDefinitionsRequest, CountRange,
    CreateJobLaunchDraftRequest, DatasetCardinality, DatasetCompatibility, DatasetInputRef,
    DatasetKind, DatasetRequirements, DatasetRoleContract, FeatureRequirement, InputRole,
    JobBatchChild, JobBatchId, JobBatchMode, JobBatchState, JobBatchSubmission,
    JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityRequest, JobCompatibilityResult,
    JobDefinitionContractSummary, JobDefinitionId, JobDefinitionVersion, JobId, JobInputContract,
    JobInputSelection, JobLaunchDraft, JobLaunchDraftId, JobLaunchSource, JobOutputConflictPolicy,
    JobOutputContract, OutputRootId, OutputTopology, PatchJobLaunchDraftRequest, PublicationMode,
    RequestedJobResources, RequestedOutputPlacement, ResolvedDatasetBindings, RoleSpec, UploadId,
    UploadInputRef,
};
pub use jobs::result::{
    JobExecutionEvent, JobLifecycleEvent, JobLifecycleState, JobResultDocument, JobViewerLink,
    OpaquePluginPayload, SequencedJobExecutionEvent,
};
pub use jobs::runtime::{
    BuildPyramidJobPayload, CellposeJobPayload, ConversionCompression, ConversionDownsampling,
    ConvertOmeZarrJobPayload, DatasetAccess, DatasetChangeEvent, DatasetChangeKind,
    InspectDatasetJobPayload, JobArtifact, JobArtifactKind, JobCapabilities, JobCleanupStatus,
    JobDefinitionSummary, JobDetail, JobEvent, JobEventPage, JobLabelPreviewSummary, JobLogSlice,
    JobManifest, JobNotification, JobNotificationReason, JobOutputRootSummary, JobOutputTarget,
    JobPhaseProgress, JobProgress, JobProgressTile, JobProjectionEvent, JobResources,
    JobRunProgress, JobStateMachine, JobSubmission, JobSummary, JobTileState,
    MeasureLabelsJobPayload, PinnedDatasetInput, PinnedDatasetLocator, PyramidDownsampleMethod,
    RegisterMergeJobPayload, SamWholeImageJobPayload, StardistJobPayload,
    TrainSam2DecoderJobPayload, TrainSamDecoderJobPayload, UploadCreateRequest, UploadFileSpec,
    UploadFileStatus, UploadSessionSummary,
};
pub use labels::contracts::{
    LabelLayerCreateRequest, LabelPaintConflictPolicy, LabelPaintRequest, LabelPaintResponse,
    LabelPaintTarget, LabelSurfacePaintRequest, LabelSurfacePaintTarget, LabelTileQuery,
    ReviewMutation, ReviewOperation,
};
pub use objects::collection::{
    BoundsColumnNames, BuildCollectionJobPayload, CanonicalDatasetId, ChannelDisplayRecipe,
    CollectionCategory, CollectionColorEncoding, CollectionColumn, CollectionColumnRole,
    CollectionColumnScope, CollectionColumnType, CollectionDatasetAuthority, CollectionEmbedding,
    CollectionEmbeddingComputation, CollectionEmbeddingDiagnostics, CollectionEmbeddingQuery,
    CollectionHistogram, CollectionHistogramGroup, CollectionHistogramRequest, CollectionId,
    CollectionJobEmbedding, CollectionJobSource, CollectionManifest, CollectionProvenance,
    CollectionRangePredicate, CollectionSource, CollectionSummary, CropPolicy,
    DatasetDisplayRecipe, DatasetId, DatasetLocatorId, DisplayRecipeId, EmbeddingId,
    EmbeddingPoint, EmbeddingSample, EmbeddingSampleQuery, IdentityDomain, ImageDisplayRecipe,
    LocatedObject, LocatorCoordinateSpace, ObjectLocator, ObjectRef, ObjectTableId,
    ObservationLookupRequest, COLLECTION_MANIFEST_VERSION,
};
pub use objects::embedding_wire::{
    decode_embedding_sample_columnar, encode_embedding_sample_columnar,
    EMBEDDING_COLUMNAR_CONTENT_TYPE,
};
pub use objects::features::{
    CategorySearch, CategoryValue, FeatureMetadata, GeneGroup, LabelInspection, LabelSummary,
    MeasurementSummary, ObjectColumn, ObjectPoint, ObjectQueryResult, ObjectSummary, RegionCount,
    SegmentationSummary, TrashEntry,
};
pub use objects::gating::{
    CategoryGate, FrameGate, GateClause, GateDefinition, PolygonGate, RangeGate, TrackGate,
    TrackStat,
};
pub use objects::query::{
    ObjectMarkersQuery, ObjectOverlayRequest, ObjectsQuery, SelectedLabel3dRequest,
    SelectedLabel3dSelection, TrailOverlay, DEFAULT_3D_OBJECT_BUDGET, DEFAULT_OBJECT_LIMIT,
};
pub use properties::{
    FinitePropertyNumber, PropertyAssignment, PropertyBag, PropertyBagEntry, PropertyDefinition,
    PropertyKey, PropertyMutationReceipt, PropertyPatch, PropertyPatchOperation, PropertyPredicate,
    PropertyProvenance, PropertyProvenanceSource, PropertyScope, PropertySourceId, PropertySubject,
    PropertySubjectKind, PropertyValue, PropertyValueKind,
};
pub use render::chunks::{
    decode_source_chunks_binary, encode_source_chunks_binary, is_content_revision_token,
    source_content_revision, SceneChunksRequest, SourceChunkScalar, SourceChunkValues,
    SourceContentChunkList, SourceContentChunksQuery, SourcePlaneChunkRegion,
    SourcePlaneChunksRequest, SourceSlabRange, MAX_CONTENT_CHUNKS_PER_GET,
    MAX_SOURCE_CHUNKS_PER_REQUEST, MAX_SOURCE_CHUNK_BYTES_PER_REQUEST,
    SOURCE_CHUNK_BUDGET_HEADER_BYTES, SOURCE_CHUNK_BUDGET_RECORD_BYTES, UNIFORM_CHUNK_MARKER,
};
pub use render::dataset::{
    AnnotationLayerWire, ChannelEdit, ChannelStateInput, ChannelSummary, DatasetImageDescriptor,
    FrameSocketChannelRequest, FrameSocketControlReply, FrameSocketRequest,
    FrameSocketVisibilityRequest, HealthResponse, LayerChannelSummary, LayerTransformValue,
    LayerVisibility, StorageBudget, TileChannelRecipe, TileDisplayRecipe, TileLayerRecipe,
};
pub use render::features::{
    FeatureManifest, FeatureSeries, FrameRequest, GroupImage, LineProfile, ProfileChannel,
    ProfileSample, RenderView, SceneSettings, TimeSelectionPolicy,
};
pub use render::gating::{
    ExportPopulation, ExportRequest, GateEvaluateRequest, GateEvaluateResponse, GatePlotKind,
    GatePlotRequest, GatePlotResponse, GateReviewMutation, GateReviewOperation, HistogramBin,
    ReviewSummary, ScatterPoint, TypedPopulation,
};
pub use render::movie::{
    BoolKeyframe, MovieCamera, MovieChannelState, MovieEasing, MovieLabelState, MovieLayerKind,
    MovieLayerState, MovieMeshStyle, MovieOutputFormat, MovieOverlayState, MovieProject,
    MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate, MovieProjection,
    MovieRenderJobPayload, MovieRenderQuality, MovieRenderSettings, MovieSceneKeyframe,
    MovieSelectedLabel3dMode, MovieTrack, MovieValidationError, QuaternionKeyframe, ScalarKeyframe,
    SceneSnapshot, U32Keyframe, Vec2Keyframe, Vec3Keyframe, Vec3fKeyframe, MOVIE_SCHEMA_VERSION,
};
pub use render::plates::{PlateDetail, PlateField, PlateTrackingResult, PlateWell};
pub use render::scene::{
    ChannelChunkOccupancy, PlanChannel, PlanLayer, RayCamera, ScenePlan, ScenePlanParameters,
    ScenePlanRequest, SourceChunkOccupancy, SourcePlan, SourcePlanChannel, SourcePlanLayer,
};
pub use render::segment::{
    SegmentDetachRequest, SegmentInfo, SegmentMapEdit, SegmentMapEditResponse, SegmentMapStatus,
    SegmentMergeRequest, SegmentSeedRef, SegmentSplitRequest, SegmentSplitResponse,
    SegmentUndoRequest,
};
pub use render::stream::{
    RenderClientId, RenderStreamId, RenderStreamRetireQuery, VolumeRenderIntent,
};
pub use render::tracking::{
    BandBin, BandResponse, DetectionPoint, LineageComponent, LineageResponse, LineageTrack,
    ResolvedTrackingObject, SeriesPoint, TrackDetail, TrackEdge, TrackSeries, TrackingBandQuery,
    TrackingLineageQuery, TrackingOverviewQuery, TrackingSeriesBatchRequest, TrackingSeriesQuery,
    TrackingSummary, TrackingTrailsQuery, TrailEvent, TrailSegment, TrailsResponse,
};
pub use render::wire::{
    BinaryLabelTile, BinaryRenderVolume, BinaryRetireVolumeScene, BinarySetVolumeScene,
    BinaryVolumeFrame, FrameCacheTelemetry, FrameCodec, FrameProgress, FrameRenderer,
    FrameSocketBinaryCommand, FrameTimings, TopOverlay, TopOverlaySegment, VolumeScene,
    MAX_RENDER_WIRE_PAYLOAD, MAX_TOP_OVERLAY_SEGMENTS, MAX_VOLUME_FRAME_PIXELS,
    MAX_VOLUME_SCENE_GATE_CLAUSES, MAX_VOLUME_SCENE_GATE_VERTICES, MAX_VOLUME_SCENE_INSTANCES,
    MAX_VOLUME_SCENE_OVERLAYS, MAX_VOLUME_SCENE_SELECTIONS, MAX_VOLUME_SCENE_SOURCES,
    RENDER_WIRE_VERSION, VOLUME_HEADER_BYTES, VOLUME_SCENE_VERSION,
};
pub use sam::contracts::{
    decode_sam_mask_patch, encode_sam_mask_patch, AnnotationClassDefinition, AnnotationClassSchema,
    AnnotationDataSplit, AnnotationSnapshot, AnnotationSnapshotCreate, AnnotationSnapshotSample,
    AnnotationSnapshotSelection, AnnotationSnapshotSummary, ModelAliasRequest, ModelArchiveRequest,
    ModelClassRole, ModelEvaluationClass, ModelEvaluationSummary, ModelQualitativePreview,
    ModelTrainingScope, SamBoxPrompt, SamMaskMode, SamMaskPatch, SamMaskPatchHeader,
    SamMaskSessionCreate, SamMaskSessionRef, SamMaskSessionState, SamMaskShape, SamMaskStroke,
    SamMaskTileDescriptor, SamMaskTilePlanes, SamPointPrompt, SamPromptSet, SamRleMask,
    SamWorkAreaChannel, SamWorkAreaImageRecipe, SegmentationDimensionality,
    SegmentationModelRevision, SegmentationPromptCapability, SegmentationTaskKind,
    MAX_SAM_MASK_PATCH_BYTES, SAM_MASK_PATCH_CONTENT_TYPE, SAM_MASK_TILE_SIDE,
};
pub use sam::interaction::{
    decode_sam_preview_binary, encode_sam_preview_binary, SamAcceptMode, SamAcceptRequest,
    SamAcceptResponse, SamMaskCandidate, SamPreviewRequest, SamPreviewResponse,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationDirection,
    SamPropagationRequest, SamPropagationState, SamPropagationStatus, SamWorkArea,
    SamWorkAreaCreate, SamWorkAreaPreviewState, SamWorkAreaPublishedResult, SamWorkAreaUpdate,
    SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
pub use sources::authority::{
    source_revision_fingerprint, source_revisions_share_fingerprint, LabelContentAuthority,
    LayerSourceAuthority, SourceIdentity,
};
pub use sources::catalog::{
    default_catalog_source_id, CatalogCreateDirectoryRequest, CatalogDirectoryList,
    CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus, CatalogSource,
    CatalogSourceCapabilities, CatalogSourceKind, DatasetList, DatasetListEntry, DatasetLocator,
    DatasetRecord, PlateListEntry,
};
pub use sources::metadata::{
    canonical_image_metadata_key, BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse,
    DatasetCatalogMetadata, DatasetImageMetadata, ImageMetadataColumnSchema, ImageMetadataDocument,
    ImageMetadataDocumentExt, ImageMetadataKeySummary, ImageMetadataPatchOperation,
    ImageMetadataPatchResult, ImageMetadataPatchStatus, ImageMetadataProperty,
    ImageMetadataPropertyExt, ImageMetadataProvenance, ImageMetadataProvenanceExt,
    ImageMetadataSchemaAccumulator, ReplaceImageMetadataRequest, IMAGE_METADATA_SCHEMA_VERSION,
};
pub use sources::version::{DatasetVersion, PinnedDatasetVersion};
pub use tracking::contracts::{
    DaughterOutcome, DaughterOutcomeSuggestion, DivisionAnnotation, DivisionOutcome,
    LineageAnnotationMutation, LineageAnnotationOperation, LineageAnnotationSnapshot,
    LineagePropertyTarget, TrackingEditRequest, TrackingEditResponse,
};
pub use tracking::lineage::{LegacyLineagePropertyKey, LineagePropertyValue};

#[cfg(test)]
mod tests;
