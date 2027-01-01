//! Domain-scoped endpoint contract facades.
//!
//! New consumers should import one or more of these modules instead of the historical
//! [`super::endpoints`] compatibility surface.  Definitions remain singletons: these modules only
//! assign ownership and cannot change method, path, codec, body, or response identity.

/// Authentication and dataset-catalogue operations.
pub mod catalog {
    pub use super::super::endpoints::{
        AuthGuest, AuthLogin, AuthLogout, AuthPolicy, AuthSessionRoute, CatalogCreateDirectory,
        CatalogDirectories, CatalogMove, CatalogRescanQuery, CatalogSourcePath,
        DatasetImageDescriptor, DatasetImageGroup, DatasetMetadataGet, DatasetMetadataReplace,
        DatasetPath, DatasetsMetadataPatch, DatasetsMetadataRefresh, DatasetsRescan,
        DatasetsScanStatus, DisplayChannels, Health, InvalidateDataset, ListDatasets, AUTH_GUEST,
        AUTH_LOGIN, AUTH_LOGOUT, AUTH_POLICY, AUTH_SESSION, CATALOG_CREATE_DIRECTORY,
        CATALOG_DIRECTORIES, CATALOG_MOVE, DATASETS_RESCAN, DATASETS_SCAN_STATUS,
        DATASET_IMAGE_GROUP, DATASET_METADATA_GET, DATASET_METADATA_PATCH,
        DATASET_METADATA_REFRESH, DATASET_METADATA_REPLACE, HEALTH, INVALIDATE_DATASET,
        LIST_DATASETS,
    };
}

/// Batch jobs, uploads, model revisions, and their operational projections.
pub mod jobs {
    pub use super::super::endpoints::{
        CompatibleJobDefinitionsRoute, CreateJobLaunchDraft, JobArtifactPath, JobDefinitions,
        JobDetailRoute, JobEventsQuery, JobLogQuery, JobPath, JobPreviewPlaneTilePath,
        JobPreviewTilePath, JobProjection, JobsApprove, JobsArtifact, JobsBatchCancel,
        JobsBatchGet, JobsCancel, JobsClear, JobsClearCompleted, JobsCompatibility,
        JobsDraftsDelete, JobsDraftsGet, JobsDraftsPatch, JobsEvents, JobsOutputRoots, JobsPause,
        JobsPreview, JobsPreviewPlaneTile, JobsPreviewTile, JobsProgress, JobsProjections,
        JobsReject, JobsResume, JobsRetry, JobsRetryCleanup, JobsStderr, JobsStdout, ListJobs,
        ModelArtifactPath, ModelRevisionPath, ModelsAliasSet, ModelsArchiveSet, ModelsList,
        ModelsPreviewArtifact, SubmitJob, SubmitJobBatch, UploadChunkPath, UploadOffsetQuery,
        UploadPath, UploadsAppend, UploadsComplete, UploadsCreate, UploadsDelete, UploadsStatus,
        COMPATIBLE_JOB_DEFINITIONS, CREATE_JOB_LAUNCH_DRAFT, JOBS_APPROVE, JOBS_CANCEL, JOBS_CLEAR,
        JOBS_CLEAR_COMPLETED, JOBS_DRAFT_DELETE, JOBS_EVENTS, JOBS_PAUSE, JOBS_PREVIEW,
        JOBS_PROGRESS, JOBS_REJECT, JOBS_RESUME, JOBS_RETRY, JOBS_RETRY_CLEANUP, JOBS_STDERR,
        JOBS_STDOUT, JOB_BATCH_CANCEL, JOB_BATCH_GET, JOB_COMPATIBILITY, JOB_DEFINITIONS,
        JOB_DETAIL, JOB_DRAFT_GET, JOB_DRAFT_PATCH, JOB_OUTPUT_ROOTS, JOB_PROJECTION, LIST_JOBS,
        MODELS_ALIAS_SET, MODELS_ARCHIVE_SET, MODELS_LIST, SUBMIT_JOB, SUBMIT_JOB_BATCH,
        UPLOADS_COMPLETE, UPLOADS_CREATE, UPLOADS_DELETE, UPLOADS_STATUS,
    };
}

/// Image, volume, scene, and portable chunk transports.
pub mod render {
    pub use super::super::endpoints::{
        DatasetImageGroup, DatasetLayerPath, DatasetPath, DatasetPlanePath, DatasetPlaneProfile, DatasetSpectrum, SpectrumQuery, SpectrumResponse,
        DatasetZarr, DatasetsThumbnail, DisplayChannelEdit, DisplayChannels,
        DisplayComparisonRestore, DisplayInstanceOverlays, DisplayLayerAdd,
        DisplayLayerDeformation, DisplayLayerDeformationReload, DisplayLayerDeformations,
        DisplayLayerOrder,
        DisplayLayerPlacement, DisplayLayerRemove, DisplayLayerTransform, DisplayLayerVisibility,
        DisplayLayersState, DisplayTopOverlay, TopOverlayReceipt, FrameSocket, GetSceneSettings, ObjectsMarkers3d, PlaneProfileQuery,
        DatasetSourceContentChunksPath, PortableChunks, PortablePlan, PortableSourceChunks,
        PortableSourceContentChunks, PortableSourcePlan,
        PortableSourceStreamRetire, RenderFrame, SetSceneSettings, ThumbnailQuery,
        DATASET_IMAGE_GROUP, DISPLAY_CHANNELS, DISPLAY_CHANNEL_EDIT, DISPLAY_COMPARISON_RESTORE,
        DISPLAY_LAYERS_STATE, DISPLAY_LAYER_ADD, DISPLAY_LAYER_DEFORMATION,
        DISPLAY_LAYER_DEFORMATIONS, DISPLAY_LAYER_DEFORMATION_RELOAD, DISPLAY_LAYER_ORDER,
        DISPLAY_LAYER_PLACEMENT,
        DISPLAY_LAYER_REMOVE, DISPLAY_LAYER_TRANSFORM, DISPLAY_LAYER_VISIBILITY, FRAME_SOCKET,
        GET_SCENE_SETTINGS, PORTABLE_PLAN, PORTABLE_SOURCE_PLAN, PORTABLE_SOURCE_STREAM_RETIRE,
        RENDER_FRAME, SET_SCENE_SETTINGS,
    };
}

/// Object tables, authored annotations, labels, proofreading, and segmentation trash.
pub mod annotations {
    pub use super::super::endpoints::{
        AnnotationDatasetSource, AnnotationImageInstance, AnnotationLayerResponse, AnnotationHandlesProject,
        AnnotationSnapshotsCreate, AnnotationSnapshotsGet, AnnotationSnapshotsList,
        AnnotationVisibility, AnnotationsAdd, AnnotationsDelete, AnnotationsDetach,
        AnnotationsGeojsonExport, AnnotationsGeojsonImport, AnnotationsInstanceOwners,
        AnnotationsInstanceSources, AnnotationsLayer, AnnotationsLayerCreate,
        AnnotationsLayerDelete, AnnotationsLayers, AnnotationsProjection,
        AnnotationsPropertiesPatch, AnnotationsRenest, AnnotationsRoiImport, AnnotationsRoiTables,
        AnnotationsSave, AnnotationsSaveRoi, AnnotationsSaveTo, AnnotationsStateReplace,
        AnnotationsUpdate, AuthoredAnnotation, DatasetAnnotationPath, DatasetFeaturePresence,
        DatasetFeatures,
        DatasetItemPath, DatasetLabelItemPath, DatasetLabelPath, DatasetLabelSegmentPath,
        DatasetLabelTilePath, DatasetLayerPath, DatasetNamePath, DatasetObjectIdPath,
        DatasetObjectItemPath, DatasetObjectRowPath, DatasetObjectsPath, DatasetPath,
        DatasetRegions, DatasetSegmentationPath, InstanceAnnotationQuery,
        InstanceAnnotationSources, LabelValueQuery, LabelsCreate, LabelsPaint, LabelsRawPlaneTile,
        LabelsReview, LabelsReviewEdit, LabelsReviewItem, LabelsSurfacePaint, LabelsValue,
        LandmarksSurfacePick, ObjectExport, ObjectGateEvaluate, ObjectGatePlot,
        ObjectCategories, ObjectReviewFromGate, ObjectsItem, ObjectsMarkers3d, ObjectsQuery, ObjectsReview,
        ObjectsReviewEdit, ObjectsRow, PhysicalObjectDisplayEdit, PhysicalObjectDocument,
        PhysicalObjectsClear, PhysicalObjectsDelete, PhysicalObjectsDisplay, PhysicalObjectsImport,
        PhysicalObjectsList, RegionQuery, SceneObjectHit, SceneObjectPickRequest,
        SceneObjectPickResponse, SceneObjectTarget, SceneObjectsPick, SegmentInfoRoute,
        SourceFeaturePresence, SourceFeaturePresenceRequest, SourceFeaturePresenceResponse,
        SegmentMapDetach, SegmentMapMerge, SegmentMapRedo, SegmentMapSplit, SegmentMapStatusRoute,
        SegmentMapUndo, SegmentationsRestore, SegmentationsTrash, SegmentationsTrashList,
    };
}

/// Interactive SAM work areas, prompts, corrections, and propagation.
pub mod sam {
    pub use super::super::endpoints::{
        DatasetItemPath, DatasetPath, DatasetPropagationSlicePath, SamAccept, SamMaskSessionCreate,
        SamMaskSessionDelete, SamMaskSessionEdit, SamPreview, SamPropagationCancel,
        SamPropagationCommit, SamPropagationCorrect, SamPropagationSlice, SamPropagationStart,
        SamPropagationStatus, SamWorkAreaClear, SamWorkAreaCreate, SamWorkAreaDelete,
        SamWorkAreaEdit, SamWorkAreaList, SamWorkAreaPreview, SamWorkAreaRead,
    };
}

/// Tracking, lineage, and time-series contracts.
pub mod tracking {
    pub use super::super::endpoints::{
        DatasetTrackPath, DatasetTrackingObjectPath, DatasetTrackingPath, TrackingAnnotations,
        TrackingAnnotationsMutate, TrackingBand, TrackingEdits, TrackingLineage, TrackingOverview,
        TrackingResolve, TrackingSeries, TrackingSeriesBatch, TrackingTrack, TrackingTrails,
        TRACKING_ANNOTATIONS, TRACKING_ANNOTATIONS_MUTATE, TRACKING_BAND, TRACKING_EDITS,
        TRACKING_LINEAGE, TRACKING_OVERVIEW, TRACKING_RESOLVE, TRACKING_SERIES,
        TRACKING_SERIES_BATCH, TRACKING_TRACK, TRACKING_TRAILS,
    };
}

/// Cross-dataset analysis collections and plate browsing.
pub mod analysis {
    pub use super::super::endpoints::{
        CollectionEmbeddingPath, CollectionObjectCropQuery, CollectionPath, CollectionsEmbedding,
        CollectionsGet, CollectionsList, CollectionsLookupObjects, CollectionsObjectCrop,
        CollectionsQueryEmbedding, CollectionsQueryEmbeddingColumnar, CollectionsQueryHistogram,
        CollectionsRefreshMetadata, CollectionsRescan, DatasetsThumbnail, EmbeddingLimitQuery,
        GetPlate, ListPlates, PlatePath,
    };
}

/// Saved views, bookmarks, movies, and snapshots.
pub mod views {
    pub use super::super::endpoints::{
        AnnotationSnapshotsCreate, AnnotationSnapshotsGet, AnnotationSnapshotsList,
        BookmarksCreate, BookmarksDelete, BookmarksGet, BookmarksList, BookmarksShare,
        BookmarksUpdate, DatasetMovieKeyframePath, DatasetPath, MoviesCreate, MoviesDelete,
        MoviesGet, MoviesList, MoviesThumbnail, MoviesUpdate, SharedViewsCreate, SharedViewsGet,
        SharedViewsList, SharedViewsRevoke, TokenPath,
    };
}

/// Generic graph tracing contracts currently used by vessel workflows.
pub mod graphs {
    pub use super::super::endpoints::{
        DatasetPath, VesselTracingPreview, VesselTracingPreviewRequest, VESSEL_TRACING_PREVIEW,
    };
}

/// Status of external search jobs: snapshots, event log, question queue and decisions.
pub mod search_status {
    pub use super::super::endpoints::{
        SearchEventsQuery, SearchSnapshotQuery, SearchSourcePath, SearchStatusAnswer,
        SearchStatusEvents, SearchStatusQuestions, SearchStatusRegister, SearchStatusSnapshot,
        SearchStatusSources, SearchStatusWithdraw, SEARCH_STATUS_ANSWER, SEARCH_STATUS_EVENTS,
        SEARCH_STATUS_QUESTIONS, SEARCH_STATUS_REGISTER, SEARCH_STATUS_SNAPSHOT,
        SEARCH_STATUS_SOURCES, SEARCH_STATUS_WITHDRAW,
    };
}

/// Fittings: members, arrangements and link sets of a fitting / registration attempt.
pub mod fittings {
    pub use super::super::endpoints::{
        ArrangementListQuery, FittingArrangementDelete, FittingArrangementPut, FittingArrangements,
        FittingGet, FittingGetQuery, FittingLinkSetDelete, FittingLinkSetPut, FittingListQuery,
        FittingPartPath, FittingPath, FittingPut, FittingWriteQuery, FittingsList,
    };
}

/// Inventory spans all domains and is intended for router assembly and contract tooling only.
pub mod registry {
    pub use super::super::endpoints::inventory;
}
