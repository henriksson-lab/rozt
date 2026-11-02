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
        Arc, Mutex, RwLock,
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
mod features;
mod image_group;
mod inspect_job;
pub mod jobs;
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
use crate::jobs::store::{DatasetPublication, JobOutputRoot, JobStore, ModelJobConfig};
use annotation_snapshot_store::AnnotationSnapshotStore;
use annotation_store::{AnnotationLayer, AnnotationStore};
use auth_store::{AuthStore, Identity};
use batch_backend::SlurmBackendConfig;
use collection_store::CollectionCatalog;
use dataset_version_store::DatasetVersionStore;
use features::store::FeatureStore;
use model_catalog::{BaseModelRuntime, ModelCatalog};
use movie_store::MovieStore;
use newvolim_protocol::{AnnotationSaveReport, RoiSaveReport, RoiTableSummary};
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
        demand_scene_plan_only, planned_scene_route_frame, portable_plane_crop_rgba,
        portable_plane_line_profile, portable_pyramid_shapes_xyz, portable_xy_crop_rgba,
        rgba_over_black_rgb, source_chunk_plan_only, ChannelStateInput, ChannelStateInputExt,
        NativePortableDrawRequest,
    },
    session::{DatasetPixels, LayerChannelSummary, LocalSession, PortableRendererContext},
};
use newvolim_protocol::{
    decode_sam_mask_patch, encode_sam_preview_binary, encode_source_chunks_binary, AccessClass,
    AnnotationLayerCreateRequest, AnnotationSaveTarget, AnnotationSceneQuery, AnnotationSnapshot,
    AnnotationSnapshotCreate, AnnotationSnapshotSummary, AuthSession, BinaryVolumeFrame,
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest,
    CatalogDirectoryList, CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus,
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, ChannelEdit,
    DatasetCatalogMetadata, DatasetId, DatasetImageDescriptor, DatasetKind, DatasetList,
    DatasetListEntry, DatasetLocator, DatasetRecord, DatasetVersion, FrameCacheTelemetry,
    FrameProgress, FrameRenderer, FrameRequest, FrameSocketControlReply,
    FrameSocketRequest as SocketRequest, FrameTimings, ImageInstanceAddRequest,
    ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit, ImageInstanceTransformEdit,
    ImageMetadataKeySummary, ImageMetadataPatchOperation, ImageMetadataPatchResult,
    ImageMetadataPatchStatus, LabelTileQuery, LayerVisibility, LoginRequest, ModelAliasRequest,
    ModelArchiveRequest, MovieProject, MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate,
    ObjectOverlayRequest, ObjectsQuery, OperationPolicy, OrthogonalPlane, PlateDetail,
    PlateListEntry, RenderView, SamAcceptMode, SamAcceptRequest, SamAcceptResponse,
    SamMaskCandidate, SamMaskMode, SamMaskSessionCreate, SamMaskSessionState, SamMaskShape,
    SamMaskStroke, SamPreviewRequest, SamPreviewResponse, SamPromptSet,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamPropagationStatus, SamRleMask, SamWorkArea, SamWorkAreaCreate, SamWorkAreaImageRecipe,
    SamWorkAreaPublishedResult, SamWorkAreaUpdate, SceneChunksRequest, ScenePlanParameters,
    ScenePlanRequest, SceneSettings, SegmentationModelRevision, SegmentationPromptCapability,
    SelectedLabel3dRequest, SourceChunkScalar, SourcePlaneChunksRequest, TileDisplayRecipe,
    VolumeRenderIntent, MAX_SAM_MASK_PATCH_BYTES, SAM_MASK_PATCH_CONTENT_TYPE,
    SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
use newvolim_residency::points::MarkerSet;
use newvolim_scene::{qupath::Annotation as QuPathAnnotation, qupath_geojson, LayerId};
#[cfg(test)]
use palace_frame::render_local_zarr_orthogonal_at_png;
use palace_frame::{CameraControls, FrameSize, PersistentRefineResult};
#[cfg(feature = "renderer-native")]
use palace_frame::{
    NativeMaskVolume, NativeProjectedMarker, PersistentFrameRenderer, PersistentRenderResult,
    ProgressiveFramePolicy, ScalarPlacement, ScalarRenderMode, ScalarTransfer,
    ScalarVolumeSelection, ScalarVolumeSource,
};
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot};
use tower_http::{
    compression::{CompressionLayer, CompressionLevel},
    cors::CorsLayer,
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
};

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

#[cfg(feature = "renderer-native")]
use render::model::PALACE_REFINEMENT_BUDGET;
use render::model::{
    FrameJob, InstalledVolumeScene, PreparedScientificScene, RenderDispatchCommand, RenderedFrame,
    SessionId, VolumeImageCodec, VolumeRenderWork, PALACE_REFINEMENT_IDLE,
};

#[cfg(feature = "renderer-native")]
use crate::render::encoding::palace_native_scalar_request;

#[cfg(test)]
use render::completion::RenderedOrthogonal;
use render::completion::{RenderCompletion, RenderOutput, RenderStageRelease, RenderedRefinement};

use http::error::CanonicalApiError;

mod dataset;
#[cfg(test)]
use dataset::annotations::annotation_dataset;
use dataset::annotations::{
    add_annotation, annotation_layer, annotation_layers, annotation_projection,
    annotation_roi_tables, bind_instance_annotations, clear_physical_objects,
    create_annotation_layer, delete_annotation, delete_annotation_layer, detach_annotation,
    edit_physical_object, export_annotation_geojson, import_annotation_geojson,
    import_annotation_roi, import_physical_objects, instance_annotation_layers,
    instance_annotation_owners, landmark_surface_pick, physical_objects, remove_physical_object,
    renest_annotation_layer, replace_annotation_state, save_annotation_layer, save_annotation_roi,
    save_annotation_to, set_annotation_visibility, update_annotation,
};
use dataset::image_group::{
    add_dataset_layer, apply_channel_edit, apply_layer_visibility, dataset_image_group,
    dataset_instance_overlays, dataset_object_markers, move_dataset_layer,
    placed_instance_overlays, remove_dataset_layer, restore_image_comparison, set_dataset_channel,
    set_dataset_image_display_state, set_dataset_layer_placement, set_dataset_layer_transform,
    set_dataset_layer_visibility, validated_image_placement,
};
use dataset::metadata::{
    dataset_channels, dataset_image_descriptor, dataset_image_metadata, metadata_key_summaries,
    patch_dataset_metadata, protocol_metadata_document, replace_dataset_image_metadata,
    resolved_image_group,
};
#[cfg(test)]
use dataset::scene::parse_focus_query;
#[cfg(test)]
use dataset::scene::parse_orientation_query;
use dataset::scene::{
    browser_scene_chunks, browser_scene_plan, browser_source_chunks, browser_source_plan,
    dataset_settings, retire_source_stream, scene_settings, set_dataset_settings,
};
use http::health::health;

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

use crate::jobs::routes::admission::submit_job;
use crate::jobs::routes::batch::{cancel_job_batch, job_batch_summary, submit_job_batch};
use crate::jobs::routes::compatibility::{
    compatible_job_definitions, job_definition_compatibility, job_definitions,
};
use crate::jobs::routes::drafts::create_job_launch_draft;
use crate::jobs::routes::drafts::delete_job_launch_draft;
use crate::jobs::routes::drafts::get_job_launch_draft;
use crate::jobs::routes::drafts::patch_job_launch_draft;
use crate::jobs::routes::monitoring::{
    job_output_roots, job_projection, job_projection_notifications, list_jobs,
};
use crate::jobs::routes::operations::{
    approve_job_review, cancel_job, clear_completed_jobs, clear_job, job_label_preview,
    job_label_preview_plane_tile, job_label_preview_tile, pause_job, reject_job_review, resume_job,
    retry_job, retry_job_cleanup,
};
use crate::jobs::routes::status::{
    job_artifact, job_detail, job_events, job_progress, job_stderr, job_stdout,
};
use crate::jobs::routes::uploads::append_upload;
use crate::jobs::routes::uploads::complete_upload;
use crate::jobs::routes::uploads::create_upload;
use crate::jobs::routes::uploads::delete_upload;
use crate::jobs::routes::uploads::get_upload;

#[cfg(test)]
use crate::catalog::directories::catalog_directories;
#[cfg(test)]
use crate::catalog::directories::catalog_directory;
use crate::catalog::directories::create_catalog_directory;
use crate::catalog::directories::list_catalog_directories;
#[cfg(test)]
use crate::catalog::directories::validate_catalog_components;
#[cfg(test)]
use crate::catalog::lifecycle::scan::dataset_publication_changed;
use crate::catalog::lifecycle::snapshot::restore_persisted_catalog;
use crate::catalog::move_transaction::move_catalog_datasets;
use crate::catalog::routes::catalog_scan_status;
use crate::catalog::routes::catalog_service;
use crate::catalog::routes::get_plate;
use crate::catalog::routes::invalidate_dataset;
use crate::catalog::routes::list_datasets;
use crate::catalog::routes::list_plates;
use crate::catalog::routes::refresh_dataset_metadata_catalog;
use crate::catalog::routes::rescan_datasets;
#[cfg(test)]
use crate::catalog::storage::move_catalog_paths;
#[cfg(test)]
use crate::plates::detail::plate_detail;

use crate::sam::application::preview::apply_sam_image_recipe;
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
use plates::model::PlateCatalog;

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

use dataset::gating::{
    dataset_object_export, dataset_object_gate_evaluate, dataset_object_gate_plot,
    dataset_region_counts, dataset_segmentation_trash, mutate_dataset_object_review_from_gate,
    restore_dataset_segmentation, trash_dataset_segmentation,
};
#[cfg(test)]
use dataset::imaging::parse_profile_channels;
use dataset::imaging::{
    apply_tile_recipe, dataset_plane_profile, dataset_thumbnail, read_zarr_asset,
};
use dataset::labels::{
    dataset_features, dataset_label_plane_ids, dataset_label_value, dataset_objects,
};
use dataset::proofreading::{
    dataset_label_review, dataset_label_review_item, dataset_object_item, dataset_object_review,
    dataset_object_row, dataset_segment_info, dataset_segment_map, detach_dataset_fragment,
    merge_dataset_segments, mutate_dataset_label_review, mutate_dataset_object_review,
    paint_dataset_label, redo_dataset_segment_map, split_dataset_segment, undo_dataset_segment_map,
};
use dataset::tracking::{
    dataset_lineage_annotations, dataset_tracking_band, dataset_tracking_lineage,
    dataset_tracking_overview, dataset_tracking_resolve, dataset_tracking_series,
    dataset_tracking_series_batch, dataset_tracking_track, dataset_tracking_trails,
    mutate_dataset_lineage_annotations, mutate_dataset_tracking,
};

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
use crate::render::dispatcher::service::close_render_session;
use crate::render::dispatcher::service::render_dispatcher;
use crate::render::dispatcher::service::session_object_markers;
#[cfg(test)]
use crate::render::routes::enqueue_render;
use crate::render::routes::frame_socket;
use crate::render::routes::render_frame;
#[cfg(test)]
use crate::render::routes::request_crosshair;
#[cfg(test)]
use crate::render::routes::resolve_frame_dataset;
#[cfg(test)]
use crate::render::validation::dataset_xyz_extent;
#[cfg(test)]
use crate::render::validation::validate_frame_extent;
use crate::render::validation::validate_render_extent;

use render::socket_state::{RefinementTelemetry, SocketRenderCompletion};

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
