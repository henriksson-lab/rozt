//! Low-frequency HTTP/JSON contracts used by the browser. High-frequency 3D scene, camera and
//! frame traffic lives in `newvolim-protocol::render_wire`, so native and WASM code cannot drift
//! through hand-maintained field names or Base64 envelopes. The remaining JSON is camelCase and
//! its spelling is pinned by native tests.

pub use crate::measurement_gate::default_size_column;
pub use crate::overlay_colors::{color_hex, hashed_color, parse_color_hex};
pub use crate::plane_mapping::{
    adaptive_plane_tile_edge, depth_scale_from_slider, drag_orientation,
    normalize_profile_channels, normalized_focus_xyz, plane_tile_level, roll_orientation,
    scale_bar_spec, slider_from_depth_scale, xy_tile_level,
};
use newvolim_api_contracts::endpoints;
pub use newvolim_protocol::decode_source_chunks_binary as source_chunks_from_le_bytes;
use newvolim_protocol::ObjectsQuery;
pub use newvolim_protocol::{
    decode_sam_preview_binary, encode_sam_mask_patch, AnalysisView, AnnotationClassDefinition,
    AnnotationClassSchema, AnnotationDataSplit, AnnotationLayerCreateRequest, AnnotationLayerKind,
    AnnotationSnapshotCreate, AnnotationSnapshotSelection, AnnotationSnapshotSummary, AuthSession,
    Axis3, BandBin, BandResponse, Bookmark, BookmarkCreate, BookmarkSummary, BookmarkUpdate,
    BoundsColumnNames, BuildCollectionJobPayload, BulkImageMetadataPatchRequest,
    BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest, CatalogDirectoryList,
    CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus, CatalogSource,
    CatalogSourceCapabilities, CatalogSourceKind, CellposeJobPayload, ChannelEdit,
    ChannelStateInput, ChannelSummary, CollectionColorEncoding, CollectionColumnRole,
    CollectionColumnScope, CollectionColumnType, CollectionEmbeddingComputation,
    CollectionEmbeddingQuery, CollectionHistogram, CollectionHistogramRequest, CollectionId,
    CollectionJobEmbedding, CollectionJobSource, CollectionManifest, CollectionRangePredicate,
    CollectionSummary, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    ConversionCompression, ConversionDownsampling, ConvertOmeZarrJobPayload,
    CreateJobLaunchDraftRequest, DatasetCatalogMetadata, DatasetId, DatasetImageDescriptor,
    DatasetImageMetadata, DatasetInputRef, DatasetList, DatasetListEntry, DatasetVersion,
    DaughterOutcome, DaughterOutcomeSuggestion, DetectionPoint, DivisionAnnotation,
    DivisionOutcome, EmbeddingId, EmbeddingPoint, EmbeddingSample, ExportPopulation, ExportRequest,
    FeatureManifest, FeatureSeries, FrameGate, FrameRequest,
    FrameSocketChannelRequest as ChannelRequest, FrameSocketControlReply as SocketReply,
    GateClause, GateDefinition, GateEvaluateRequest, GateEvaluateResponse, GatePlotKind,
    GatePlotRequest, GatePlotResponse, GateReviewMutation, GateReviewOperation, GroupImage,
    HistogramBin, ImageChannelDisplayState, ImageInstanceAddRequest, ImageInstanceDisplayState,
    ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit, ImageInstanceOverlays,
    ImageInstancePlacementEdit, ImageInstanceTransformEdit, ImageMetadataDocument,
    ImageMetadataKeySummary, ImageMetadataPatchOperation, ImageMetadataPatchStatus,
    ImageMetadataProperty, InputRole, JobBatchSubmission, JobBatchSubmissionResult,
    JobCompatibilityRequest, JobCompatibilityResult, JobDefinitionContractSummary, JobDefinitionId,
    JobDefinitionSummary, JobDefinitionVersion, JobDetail, JobEventPage, JobInputSelection,
    JobLabelPreviewSummary, JobLaunchDraft, JobLaunchDraftId, JobLaunchSource, JobLifecycleState,
    JobLogSlice, JobNotification, JobOutputConflictPolicy, JobOutputRootSummary, JobOutputTarget,
    JobPhaseProgress, JobRunProgress, JobSubmission, JobSummary, JobTileState, JobViewerLink,
    LabelPaintConflictPolicy, LabelPaintRequest, LabelPaintResponse, LabelPaintTarget,
    LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData, LandmarkPosition,
    LandmarkSurfacePickRequest, LandmarkSurfacePickResponse, LandmarkSurfaceTarget,
    LayerChannelSummary, LayerVisibility, LineProfile as LineProfileResponse,
    LineageAnnotationMutation, LineageAnnotationOperation, LineageAnnotationSnapshot,
    LineageComponent, LineagePropertyTarget, LineagePropertyValue, LineageResponse, LineageTrack,
    LocatedObject, LocatorCoordinateSpace, LoginRequest, MeasureLabelsJobPayload,
    ModelAliasRequest, ModelArchiveRequest, ModelTrainingScope, MovieCamera, MovieChannelState,
    MovieEasing, MovieLabelState, MovieLayerKind, MovieLayerState, MovieOutputFormat,
    MovieOverlayState, MovieProject, MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate,
    MovieProjection, MovieRenderJobPayload, MovieRenderQuality, MovieRenderSettings,
    MovieSceneKeyframe, MovieSelectedLabel3dMode, MovieTrack, ObjectLocator, ObjectOverlayRequest,
    ObjectRef, ObservationLookupRequest, OrthogonalPlane, PerPlane, PersistedUiCapability,
    PlaneFrame, PlateDetail, PlateField, PlateListEntry, PlateTrackingResult, PlateWell,
    PolygonGate, ProfileChannel, ProfileSample, QuaternionKeyframe, RangeGate,
    RegisterMergeJobPayload, RenderView, ReplaceImageMetadataRequest, RequestedJobResources,
    RequestedOutputPlacement, ResolvedTrackingObject as Resolved, ReviewMutation, ReviewOperation,
    ReviewSummary, RigidPlacement, SamAcceptMode, SamAcceptRequest, SamAcceptResponse,
    SamBoxPrompt, SamMaskCandidate, SamMaskMode, SamMaskPatch, SamMaskPatchHeader,
    SamMaskSessionCreate, SamMaskSessionRef, SamMaskSessionState, SamMaskShape, SamMaskStroke,
    SamMaskTileDescriptor, SamMaskTilePlanes, SamPointPrompt, SamPreviewRequest,
    SamPreviewResponse, SamPromptSet, SamPropagationCommitRequest, SamPropagationCorrection,
    SamPropagationDirection, SamPropagationRequest, SamPropagationState, SamPropagationStatus,
    SamRleMask, SamWholeImageJobPayload, SamWorkArea, SamWorkAreaChannel, SamWorkAreaCreate,
    SamWorkAreaImageRecipe, SamWorkAreaUpdate, SavedChannelWindow, SavedGateClause,
    SavedGateDefinition, SavedGatePlot, SavedImageInstance, ScalarKeyframe, ScatterPoint,
    SceneChunksRequest, SceneSettings, SceneSnapshot, SegmentDetachRequest, SegmentInfo,
    SegmentMapEditResponse, SegmentMapStatus, SegmentMergeRequest, SegmentSplitRequest,
    SegmentSplitResponse, SegmentUndoRequest, SegmentationModelRevision,
    SegmentationPromptCapability, SelectedLabel3dRequest, SelectedLabel3dSelection, SeriesPoint,
    ShareCurrentView, ShareLink, SharedView, SharedViewSummary, SourceChunkValues,
    SourcePlaneChunksRequest, StardistJobPayload, StorageBudget, TileChannelRecipe,
    TileDisplayRecipe, TileLayerRecipe, TimeSelectionPolicy, TrackDetail, TrackEdge, TrackGate,
    TrackSeries, TrackStat, TrackingBandQuery, TrackingEditRequest, TrackingEditResponse,
    TrackingLineageQuery, TrackingOverviewQuery, TrackingSeriesBatchRequest, TrackingSeriesQuery,
    TrackingSummary, TrackingTrailsQuery, TrailEvent, TrailSegment, TrailsResponse,
    TrainSamDecoderJobPayload, TypedPopulation, U32Keyframe, UploadCreateRequest, UploadFileSpec,
    UploadSessionSummary, Vec3Keyframe, ViewerSnapshot, WorkspaceView, COLLECTION_MANIFEST_VERSION,
    MOVIE_SCHEMA_VERSION, SAM_MASK_PATCH_CONTENT_TYPE, SAM_MASK_TILE_SIDE, VIEWER_SNAPSHOT_VERSION,
};
pub use newvolim_protocol::{
    AnnotationSaveReport, FeatureMetadata, LabelInspection, LabelSummary, MeasurementSummary,
    ObjectColumn, ObjectPoint, ObjectQueryResult, ObjectSummary, RegionCount, RoiSaveReport,
    RoiTableSummary, SegmentationSummary, TrashEntry,
};
use newvolim_scene::qupath::Annotation;
mod annotations;
mod auth_catalog;
mod collections;
mod core;
mod jobs;
mod render;
mod views;

pub use annotations::{
    annotation_layer_url, annotation_layers_url, annotation_projection_url,
    annotation_roi_import_url, annotation_roi_tables_url, annotation_snapshots_url, features_url,
    label_paint_url, label_review_item_url, label_review_url, label_value_url,
    landmark_surface_pick_url, layer_order_url, layer_placement_url, layer_transform_url,
    layer_url, layer_visibility_url, object_export_url, object_gate_evaluate_url,
    object_gate_plot_url, object_item_url, object_markers_url, object_review_from_gate_url,
    object_review_url, object_row_url, objects_url, physical_objects_url, raw_label_plane_tile_url,
    regions_url, sam_accept_url, sam_mask_session_url, sam_mask_sessions_url, sam_preview_url,
    sam_propagation_commit_url, sam_propagation_correct_url, sam_propagation_slice_url,
    sam_propagation_url, sam_propagations_url, sam_work_area_preview_url,
    sam_work_area_prompts_url, sam_work_area_url, sam_work_areas_url, segment_map_url,
    segmentation_restore_url, segmentation_trash_url, segmentation_url, AnnotationLayer,
};
pub(crate) use annotations::{
    features_target, label_review_target, label_value_target, object_item_target,
    object_review_target, object_row_target, objects_target, segment_map_target,
};
pub use auth_catalog::{
    auth_guest_url, auth_login_url, auth_logout_url, auth_session_url,
    catalog_create_directory_url, catalog_directories_url, catalog_move_url, channels_url,
    dataset_image_url, dataset_metadata_url, datasets_metadata_refresh_url, datasets_metadata_url,
    datasets_rescan_url, datasets_url, image_group_url,
};
pub use collections::{
    collection_embedding_query_url, collection_embedding_url, collection_histogram_query_url,
    collection_object_crop_url, collection_object_lookup_url, collection_refresh_metadata_url,
    collection_url, collections_url, dataset_thumbnail_url, plate_url, plates_url,
};
use core::{
    dataset_label_route_path, dataset_layer_route_path, dataset_objects_route_path,
    dataset_route_path, empty_route_path,
};
pub(crate) use core::{
    decode_websocket_binary, decode_websocket_text, encode_websocket_binary, route_path,
    route_target, websocket_target, JsonRoute, RouteTarget, WebSocketBinaryDecode,
    WebSocketBinaryEncode,
};
pub use jobs::{
    compatible_job_definitions_url, completed_jobs_url, job_action_url, job_artifact_url,
    job_batches_url, job_compatibility_url, job_definitions_url, job_events_url,
    job_label_preview_plane_tile_url, job_label_preview_tile_url, job_label_preview_url,
    job_launch_draft_url, job_launch_drafts_url, job_log_url, job_output_roots_url,
    job_progress_url, job_projection_url, job_url, jobs_socket_url, jobs_url, model_aliases_url,
    model_archive_url, models_url,
};
#[cfg(target_arch = "wasm32")]
pub use render::view_scope;
pub use render::{
    api_origin, chunks_from_le_bytes, frames_socket_url, install_render_client, install_view_scope,
    layer_source_authorities, layers_state_url, layers_url, plane_profile_url,
    raw_plane_channel_enabled, render_client, retire_source_stream_url, scene_chunks_url,
    scoped_url, settings_url, source_chunks_url, words_from_le_bytes,
};
pub use views::{
    bookmark_share_url, bookmark_url, bookmarks_url, movie_keyframe_thumbnail_url, movie_url,
    movies_url, shared_view_url, shared_views_url,
};
/// Dataset path segments are escaped so a stray character cannot change the route.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_map_route_uses_the_typed_contract() {
        assert_eq!(
            segment_map_url("http://h", "em", "frag"),
            "http://h/v1/datasets/em/labels/frag/segment-map"
        );
    }

    #[test]
    fn raw_plane_requests_only_enabled_channels_of_visible_layers() {
        let mut layers: Vec<LayerChannelSummary> = serde_json::from_str(
            r#"[{"layerId":7,"instanceId":"primary","datasetId":"many","publication":1,"sourceRevision":"r1","sourcePath":"/many.zarr","name":"image","visible":true,"transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"channels":[{"sourceIndex":0,"enabled":false,"colorSrgb":[255,0,0],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0},{"sourceIndex":10,"enabled":true,"colorSrgb":[0,255,0],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0}]}]"#,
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
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            focus_xyz: None,
            dataset: "demo".into(),
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
            width: 256,
            height: 192,
            orbit_x: 30,
            orbit_y: -20,
            zoom: 1.5,
            orientation: None,
            request_id: 7,
            view_generation: 0,
            scene_revision: 0,
            view: RenderView::Volume,
            render_intent: newvolim_protocol::VolumeRenderIntent::Interactive,
            depth: false,
            lossy_interactive: false,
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
            serde_json::json!({"renderClient":1,"dataset":"demo","width":256,"height":192,"orbitX":30,"orbitY":-20,"zoom":1.5,"requestId":7,"view":"volume","renderIntent":"interactive","sliceAxis":2})
        );
        assert_eq!(
            serde_json::to_value(newvolim_protocol::VolumeRenderIntent::Final).unwrap(),
            serde_json::json!("final")
        );
        let orthogonal = serde_json::to_value(FrameRequest {
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            focus_xyz: None,
            dataset: "demo".into(),
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: None,
            request_id: 8,
            view_generation: 0,
            scene_revision: 0,
            view: RenderView::Orthogonal,
            render_intent: newvolim_protocol::VolumeRenderIntent::Settled,
            depth: false,
            lossy_interactive: false,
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
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            focus_xyz: None,
            dataset: "demo".into(),
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
            width: 256,
            height: 192,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: Some([0.0, 0.0, 0.0, 1.0]),
            request_id: 9,
            view_generation: 0,
            scene_revision: 0,
            view: RenderView::Volume,
            render_intent: newvolim_protocol::VolumeRenderIntent::Settled,
            depth: false,
            lossy_interactive: false,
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
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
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
            r#"{"type":"channels","requestId":6,"dataset":"demo","layers":[{"layerId":1,"instanceId":"peer","datasetId":"demo","publication":1,"sourceRevision":"rev1","sourcePath":"/fixture/demo.zarr","transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"name":"image","visible":true,"channels":[{"sourceIndex":0,"enabled":true,"colorSrgb":[1,2,3],"windowStart":0.0,"windowEnd":1.0,"opacity":1.0}]}]}"#,
        )
        .unwrap();
        assert!(
            matches!(reply, SocketReply::Channels { ref layers, .. } if layers[0].channels[0].color_srgb == [1, 2, 3] && layers[0].storage.is_none())
        );
        // A layer's storage assessment, as the server serializes `StorageBudget`.
        let layer: LayerChannelSummary = serde_json::from_str(
            r#"{"layerId":1,"instanceId":"peer","datasetId":"demo","publication":1,"sourceRevision":"rev1","sourcePath":"/fixture/demo.zarr","transform":{"scale":[1,1,1],"translation":[0,0,0]},"sourceTransform":{"scale":[1,1,1],"translation":[0,0,0]},"name":"image","visible":true,"channels":[],"storage":{"levels":1,"pyramid":false,"dtype":"uint16","dtypeBytes":2,"channels":1,"level0ShapeZyx":[1030,2387,1422],"level0ChunkZyx":[160,640,640],"level0ChunkBytes":131072000,"coarsestShapeZyx":[1030,2387,1422],"coarsestChunkZyx":[160,640,640],"coarsestChunkBytes":131072000,"coarsestLevelBytes":6992381320,"finest3dLevel":null,"overview3d":false,"fitView2dDecodeBytes":6291456000,"suggestedChunkZyx":[64,128,128],"threeDError":"Cannot render 3D: …","threeDWarning":null,"twoDError":null}}"#,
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
        let marker_url = object_markers_url("http://h", "demo", &[], &[], 1000, 2);
        assert!(marker_url
            .starts_with("http://h/v1/datasets/demo/objects-3d?render=markers-v6&overlays="));
        assert!(marker_url.contains("&budget=1000&v=2"));
        assert_eq!(frames_socket_url("http://h:1"), "ws://h:1/v1/frames");
        assert_eq!(frames_socket_url("https://h"), "wss://h/v1/frames");
        assert_eq!(jobs_socket_url("https://h"), "wss://h/v2/jobs/projections");
        assert_eq!(
            job_projection_url("http://h"),
            "http://h/v2/jobs/projection"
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
        assert_eq!(adaptive_plane_tile_edge([0.5, 1.0]), 512);
        assert_eq!(adaptive_plane_tile_edge([1.1, 1.0]), 512);
        assert_eq!(adaptive_plane_tile_edge([2.0, 1.0]), 256);
        assert_eq!(adaptive_plane_tile_edge([4.25, 3.0]), 128);
        assert_eq!(adaptive_plane_tile_edge([20.0, 10.0]), 64);
        let body = serde_json::to_value(SceneChunksRequest {
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            batch_generation: 9,
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
            source: newvolim_protocol::SourceIdentity {
                dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_image".into()).unwrap(),
                publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                    newvolim_protocol::DatasetVersion(1),
                )
                .unwrap(),
                source_revision: "rev-1".into(),
                layer_instance: "primary".into(),
                timepoint: 0,
            },
            layer_id: 1,
            level: 2,
            source_index: 0,
            chunks: vec![newvolim_protocol::Xyz::new(0, 0, 5)],
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"renderClient":1,"batchGeneration":9,"renderStream":0,"source":{"datasetId":"ds_image","publication":1,"sourceRevision":"rev-1","layerInstance":"primary","timepoint":0},"layerId":1,"level":2,"sourceIndex":0,"chunks":[[0,0,5]]})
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

mod tracking;
pub(crate) use tracking::tracking_annotations_target;
pub use tracking::tracking_annotations_url;
pub(crate) use tracking::tracking_band_target;
pub use tracking::tracking_band_url;
pub use tracking::tracking_base;
pub(crate) use tracking::tracking_lineage_target;
pub use tracking::tracking_lineage_url;
pub use tracking::tracking_overview_url;
pub(crate) use tracking::tracking_resolve_target;
pub use tracking::tracking_resolve_url;
pub(crate) use tracking::tracking_series_target;
pub use tracking::tracking_series_url;
pub(crate) use tracking::tracking_track_target;
pub use tracking::tracking_track_url;
pub(crate) use tracking::tracking_trails_target;
pub use tracking::tracking_trails_url;
pub use tracking::{link_kind_name, track_reason_name, PaneTrails};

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
        assert!(url.ends_with("&max=10000&anyTime=true&tracks=7%2C9"));
        let band = tracking_band_url("o", "d", "cells", "mean x", 2, [0.0; 6], None);
        assert!(band.contains("column=mean+x"));
        let gate: GateClause =
            serde_json::from_str(r#"{"track":{"column":"s","stat":"delta","min":0,"max":1}}"#)
                .unwrap();
        assert!(matches!(gate, GateClause::Track { .. }));
    }

    #[test]
    fn tracking_targets_and_legacy_url_facade_share_the_route_contract() {
        let origin = "https://viewer.example";
        assert_eq!(
            tracking_track_target(origin, "dataset", "cells", 17)
                .unwrap()
                .to_string(),
            tracking_track_url(origin, "dataset", "cells", 17)
        );
        assert_eq!(
            tracking_annotations_target(origin, "dataset", "cells")
                .unwrap()
                .to_string(),
            tracking_annotations_url(origin, "dataset", "cells")
        );
        assert_eq!(
            tracking_resolve_target(origin, "dataset", "cells", 42)
                .unwrap()
                .to_string(),
            tracking_resolve_url(origin, "dataset", "cells", 42)
        );
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;

    #[test]
    fn browser_api_does_not_redeclare_contract_paths() {
        let source = include_str!("api.rs");
        assert!(!source.contains(concat!("\"", "/v", "1/")));
        assert!(!source.contains(concat!("\"", "/v", "2/")));
        assert!(!source.contains(concat!("endpoints::", "Legacy")));
    }

    #[test]
    fn dataset_entries_read_the_server_overlay_fields() {
        let entry: DatasetListEntry = serde_json::from_str(
            r#"{"datasetId":"ds_overlay","name":"o","path":["r","o"],"overlayOf":"img","overlays":[]}"#,
        )
        .unwrap();
        assert_eq!(entry.overlay_of.as_deref(), Some("img"));
        let image: DatasetListEntry = serde_json::from_str(
            r#"{"datasetId":"ds_image","name":"img","path":["img"],"overlays":["o"]}"#,
        )
        .unwrap();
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
