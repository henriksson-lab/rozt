#[cfg(not(target_arch = "wasm32"))]
use super::core::route_inventory_entry;
use super::core::{
    CompatibilityPolicy, DeleteRouteContract, Endpoint, GetRouteContract,
    HttpMethod, PatchRouteContract, PostRouteContract, PutRouteContract, RouteContract,
    RouteInventoryEntry, TypedJsonRouteContract, WebSocketRouteContract, WireContentType,
};
use newvolim_protocol::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The on-top overlay a view session now holds.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopOverlayReceipt {
    pub revision: u64,
    pub segments: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelRevisionPath {
    pub model_id: String,
    pub revision_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadPath {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobArtifactPath {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelArtifactPath {
    pub model_id: String,
    pub revision_id: String,
    pub role: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadChunkPath {
    pub id: String,
    pub index: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadOffsetQuery {
    pub offset: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobPreviewTilePath {
    pub id: String,
    pub level: usize,
    pub tile_x: u32,
    pub tile_y: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobPreviewPlaneTilePath {
    pub id: String,
    pub plane: String,
    pub level: usize,
    pub cut: u32,
    pub tile_u: u32,
    pub tile_v: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionObjectCropQuery {
    pub collection_created_at_ms: u64,
    pub dataset_id: String,
    pub table_id: String,
    pub identity_domain: String,
    pub object_id: u64,
    pub source_revision: String,
    #[serde(default)]
    pub timepoint: Option<u32>,
    #[serde(default = "default_collection_crop_side")]
    pub side: u32,
    #[serde(default)]
    pub contrast_low: f64,
    #[serde(default = "default_collection_contrast_high")]
    pub contrast_high: f64,
    #[serde(default)]
    pub invert: bool,
}

const fn default_collection_crop_side() -> u32 {
    768
}
const fn default_collection_contrast_high() -> f64 {
    1.0
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VesselTracingPreviewRequest {
    pub source_revision: String,
    #[serde(default)]
    pub source_group: Vec<[f64; 3]>,
    #[serde(default)]
    pub target_groups: Vec<Vec<[f64; 3]>>,
    #[serde(default)]
    pub required_points: Vec<[f64; 3]>,
    #[serde(default = "default_vessel_tolerance")]
    pub required_point_tolerance_voxels: f64,
    #[serde(default)]
    pub existing_graph: Option<newvolim_protocol::TraceGraphData>,
    #[serde(default = "default_vessel_branch_search")]
    pub branch_search_voxels: f64,
    pub margin_voxels: [u32; 3],
    pub channel: u32,
    pub timepoint: u32,
    pub dark_lumen: bool,
    pub allowed_intensity_floor: f64,
    pub require_wall_support: bool,
    pub wall_search_voxels: u32,
    pub intensity_range: [f64; 2],
    pub background_threshold: f64,
}

const fn default_vessel_tolerance() -> f64 {
    1.0
}
const fn default_vessel_branch_search() -> f64 {
    16.0
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionEmbeddingPath {
    pub id: String,
    pub embedding_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingLimitQuery {
    #[serde(default = "default_collection_sample_limit")]
    pub limit: u32,
}

const fn default_collection_sample_limit() -> u32 {
    50_000
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogRescanQuery {
    #[serde(default)]
    pub full: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobEventsQuery {
    #[serde(default)]
    pub since: u64,
    #[serde(default = "default_job_event_limit")]
    pub limit: usize,
}

const fn default_job_event_limit() -> usize {
    200
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobLogQuery {
    #[serde(default)]
    pub offset: u64,
    #[serde(default = "default_job_log_limit")]
    pub limit: usize,
}

const fn default_job_log_limit() -> usize {
    64 * 1024
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobPath {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionPath {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPath {
    pub dataset: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLayerPath {
    pub dataset: String,
    pub layer: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetNamePath {
    pub dataset: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetAnnotationPath {
    pub dataset: String,
    pub layer: u64,
    pub id: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetObjectIdPath {
    pub dataset: String,
    pub id: u64,
}

pub type AuthoredAnnotation = newvolim_scene::authoring::Annotation;
pub type AnnotationLayerResponse = newvolim_protocol::AnnotationLayerWire<Vec<AuthoredAnnotation>>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationDatasetSource {
    pub dataset_id: String,
    pub source_revision: String,
    pub layers: Vec<AnnotationLayerResponse>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationImageInstance {
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstanceAnnotationSources {
    pub sources: Vec<AnnotationDatasetSource>,
    pub instances: Vec<AnnotationImageInstance>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstanceAnnotationQuery {
    pub recipe: Option<newvolim_protocol::QueryValueV1<newvolim_protocol::TileDisplayRecipe>>,
    pub annotation_visibility:
        Option<newvolim_protocol::QueryValueV1<Vec<newvolim_protocol::MovieLayerState>>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhysicalObjectDocument {
    pub format_version: u32,
    pub dataset_root: String,
    pub coordinate_units: String,
    pub annotations: Vec<newvolim_scene::Annotation>,
}

/// Atomically combine retained surface partitions into one selectable object.
#[derive(Clone,Debug,Deserialize,PartialEq,Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct PhysicalObjectGroupRequest {
    pub ids:Vec<u64>,
    pub label:String,
    pub opacity:Option<f32>,
}

/// Camera-independent scene recipe plus the exact displayed camera pixel.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneObjectPickRequest {
    pub width: u32,
    pub height: u32,
    pub pixel: [u32; 2],
    pub scene: newvolim_protocol::SceneSnapshot,
    /// Normalized fitted-camera focus, as in the renderer's camera-draw request.
    pub focus_xyz: Option<[f32; 3]>,
    pub image_volume_visible: bool,
    /// 2D pick: the world point under the cursor on a displayed plane, in the reference
    /// layer's voxel-edge convention. When set, the camera fields are ignored and image
    /// channels are listed where they hold displayed tissue at that point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_world_xyz: Option<[f64; 3]>,
    /// 2D pick: world displacement of one reference voxel along the pane's horizontal and
    /// vertical axes. With it, a click on a dark lumen or just beside an edge still finds the
    /// image whose tissue surrounds or touches the point on the displayed plane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_world_axes: Option<[[f64; 3]; 2]>,
    /// Image instance IDs the viewer marked "exclude from picking"; their channels are never
    /// reported as hits, in 2D or 3D.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_instances: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SceneObjectTarget {
    Mesh { id: u64 },
    ImageChannel { layer_id: u64, channel: u32 },
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScenePhysicalPosition {
    pub physical_xyz: [f64; 3],
    pub coordinate_units: [Option<String>; 3],
    /// Level-0 voxel coordinate of the picked image surface, when the hit is an image isosurface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voxel_xyz: Option<[f64; 3]>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneObjectHit {
    pub target: SceneObjectTarget,
    pub label: String,
    pub distance: f64,
    /// Exact immutable intersection, never the camera focus or a mesh vertex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_position: Option<ScenePhysicalPosition>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SceneObjectPickResponse {
    /// One nearest hit per object, including objects behind other surfaces.
    /// Image channels are listed only where the ray (or plane point) meets displayed tissue:
    /// a sample above the channel's window start inside its placed volume.
    pub hits: Vec<SceneObjectHit>,
}

/// Exact physical hit positions, using the same ray and geometry as the context picker.
#[derive(Clone,Debug,Deserialize,PartialEq,Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct SceneObjectSurfaceHit {pub hit:SceneObjectHit,pub physical_xyz:[f64;3]}
#[derive(Clone,Debug,Deserialize,PartialEq,Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct SceneObjectSurfacePickResponse {pub hits:Vec<SceneObjectSurfaceHit>,pub coordinate_units:[Option<String>;3]}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhysicalObjectDisplayEdit {
    pub label: Option<String>,
    pub color_srgb: Option<[u8; 3]>,
    pub opacity: Option<f32>,
    pub color_override_srgb: Option<[u8; 3]>,
    pub reset_color: Option<bool>,
    pub visible: Option<bool>,
    pub wireframe: Option<bool>,
    pub smooth_shading: Option<bool>,
    pub two_sided: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationVisibility {
    pub visible: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlatePath {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetObjectsPath {
    pub dataset: String,
    pub objects: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLabelPath {
    pub dataset: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetAssetPath {
    pub dataset: String,
    pub asset: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetItemPath {
    pub dataset: String,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenPath {
    pub token: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetMovieKeyframePath {
    pub dataset: String,
    pub id: String,
    pub keyframe: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPropagationSlicePath {
    pub dataset: String,
    pub id: String,
    pub z: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLabelTilePath {
    pub dataset: String,
    pub label: String,
    pub plane: String,
    pub level: usize,
    pub cut: u32,
    pub tile_u: u32,
    pub tile_v: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetObjectRowPath {
    pub dataset: String,
    pub objects: String,
    pub row: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetObjectItemPath {
    pub dataset: String,
    pub objects: String,
    pub id: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLabelItemPath {
    pub dataset: String,
    pub label: String,
    pub id: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetSegmentationPath {
    pub dataset: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetPlanePath {
    pub dataset: String,
    pub plane: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LabelValueQuery {
    pub x: u32,
    pub y: u32,
    #[serde(default)]
    pub z: u32,
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegionQuery {
    pub label: String,
    pub objects: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThumbnailQuery {
    pub side: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaneProfileQuery {
    pub level: u32,
    pub u0: f64,
    pub v0: f64,
    pub u1: f64,
    pub v1: f64,
    pub cut: f64,
    pub channels: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLabelSegmentPath {
    pub dataset: String,
    pub label: String,
    pub segment: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetTrackingPath {
    pub dataset: String,
    pub objects: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetTrackPath {
    pub dataset: String,
    pub objects: String,
    pub track: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetTrackingObjectPath {
    pub dataset: String,
    pub objects: String,
    pub id: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogSourcePath {
    pub source: String,
}

declare_route!(
    HEALTH,
    Health,
    Get,
    "/health",
    body = (),
    response = HealthResponse,
    access = AccessClass::Public
);
declare_route!(
    AUTH_SESSION,
    AuthSessionRoute,
    Get,
    "/v1/auth/session",
    body = (),
    response = AuthSession,
    access = AccessClass::Public
);
declare_route!(
    AUTH_LOGIN,
    AuthLogin,
    Post,
    "/v1/auth/login",
    body = LoginRequest,
    response = AuthSession,
    access = AccessClass::Public
);
declare_route!(
    AUTH_GUEST,
    AuthGuest,
    Post,
    "/v1/auth/guest",
    body = (),
    response = AuthSession,
    access = AccessClass::Public
);
declare_route!(
    AUTH_LOGOUT,
    AuthLogout,
    Post,
    "/v1/auth/logout",
    body = (),
    response = AuthSession,
    access = AccessClass::Read
);
declare_route!(AUTH_POLICY, AuthPolicy, Get, "/v1/auth/policy", body = (), response = Vec<OperationPolicy>, access = AccessClass::Read);
declare_route!(
    LIST_DATASETS,
    ListDatasets,
    Get,
    "/v1/datasets",
    body = (),
    response = DatasetList,
    access = AccessClass::Read
);
declare_route!(
    RESOLVE_DATASET_CATALOG,
    ResolveDatasetCatalog,
    Get,
    "/v1/datasets/{dataset}/catalog-record",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = DatasetList,
    access = AccessClass::Read
);
declare_route!(
    CATALOG_DIRECTORIES,
    CatalogDirectories,
    Get,
    "/v1/catalog/sources/{source}/directories",
    path_params = CatalogSourcePath,
    query = NoParameters,
    body = (),
    response = CatalogDirectoryList,
    access = AccessClass::Read
);
declare_route!(
    CATALOG_CREATE_DIRECTORY,
    CatalogCreateDirectory,
    Post,
    "/v1/catalog/directories",
    body = CatalogCreateDirectoryRequest,
    response = CatalogDirectoryList,
    access = AccessClass::Write
);
declare_route!(
    CATALOG_MOVE,
    CatalogMove,
    Post,
    "/v1/catalog/move",
    body = CatalogMoveDatasetsRequest,
    response = DatasetList,
    access = AccessClass::Write
);

declare_route!(
    LIST_JOBS,
    ListJobs,
    Get,
    "/v1/jobs",
    body = (),
    response = Vec<JobSummary>, access = AccessClass::Read
);
declare_route!(
    JOB_PROJECTION,
    JobProjection,
    Get,
    "/v2/jobs/projection",
    body = (),
    response = JobProjectionEvent,
    access = AccessClass::Read
);
declare_route!(
    SUBMIT_JOB,
    SubmitJob,
    Post,
    "/v1/jobs",
    body = JobSubmission,
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOB_DETAIL,
    JobDetailRoute,
    Get,
    "/v1/jobs/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobDetail,
    access = AccessClass::Read
);
declare_route!(
    JOB_DEFINITIONS,
    JobDefinitions,
    Get,
    "/v1/job-definitions",
    body = (),
    response = Vec<JobDefinitionSummary>, access = AccessClass::Read
);
declare_route!(
    COMPATIBLE_JOB_DEFINITIONS,
    CompatibleJobDefinitionsRoute,
    Post,
    "/v2/job-definitions/compatible",
    body = CompatibleJobDefinitionsRequest,
    response = CompatibleJobDefinitions,
    access = AccessClass::Read
);
declare_route!(
    CREATE_JOB_LAUNCH_DRAFT,
    CreateJobLaunchDraft,
    Post,
    "/v2/job-launch-drafts",
    body = CreateJobLaunchDraftRequest,
    response = JobLaunchDraft,
    access = AccessClass::Jobs
);
declare_route!(
    SUBMIT_JOB_BATCH,
    SubmitJobBatch,
    Post,
    "/v2/job-batches",
    body = JobBatchSubmission,
    response = JobBatchSubmissionResult,
    access = AccessClass::Jobs
);
declare_route!(
    DATASET_METADATA_REFRESH,
    DatasetsMetadataRefresh,
    Post,
    "/v1/datasets/metadata/refresh",
    body = (),
    response = DatasetList,
    access = AccessClass::Read
);
declare_route!(
    DATASET_METADATA_PATCH,
    DatasetsMetadataPatch,
    Patch,
    "/v1/datasets/metadata",
    body = BulkImageMetadataPatchRequest,
    response = BulkImageMetadataPatchResponse,
    access = AccessClass::Write
);
declare_route!(COLLECTIONS_LIST, CollectionsList, Get, "/v1/collections", body = (), response = Vec<CollectionSummary>, access = AccessClass::Read);
declare_route!(
    COLLECTION_GET,
    CollectionsGet,
    Get,
    "/v1/collections/{id}",
    path_params = CollectionPath,
    query = NoParameters,
    body = (),
    response = CollectionManifest,
    access = AccessClass::Read
);
declare_route!(
    COLLECTION_REFRESH_METADATA,
    CollectionsRefreshMetadata,
    Post,
    "/v1/collections/{id}/refresh-metadata",
    path_params = CollectionPath,
    query = NoParameters,
    body = (),
    response = CollectionManifest,
    access = AccessClass::Write
);
declare_route!(
    DATASET_METADATA_GET,
    DatasetMetadataGet,
    Get,
    "/v1/datasets/{dataset}/metadata",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = DatasetImageMetadata,
    access = AccessClass::Read
);
declare_route!(
    DATASET_METADATA_REPLACE,
    DatasetMetadataReplace,
    Put,
    "/v1/datasets/{dataset}/metadata",
    path_params = DatasetPath,
    query = NoParameters,
    body = ReplaceImageMetadataRequest,
    response = DatasetImageMetadata,
    access = AccessClass::Write
);
declare_route!(
    JOB_COMPATIBILITY,
    JobsCompatibility,
    Post,
    "/v2/job-definitions/compatibility",
    body = JobCompatibilityRequest,
    response = JobCompatibilityResult,
    access = AccessClass::Read
);
declare_route!(
    JOB_DRAFT_GET,
    JobsDraftsGet,
    Get,
    "/v2/job-launch-drafts/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobLaunchDraft,
    access = AccessClass::Read
);
declare_route!(
    JOB_DRAFT_PATCH,
    JobsDraftsPatch,
    Patch,
    "/v2/job-launch-drafts/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = PatchJobLaunchDraftRequest,
    response = JobLaunchDraft,
    access = AccessClass::Jobs
);
declare_route!(
    JOB_BATCH_GET,
    JobsBatchGet,
    Get,
    "/v2/job-batches/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobBatchSummary,
    access = AccessClass::Read
);
declare_route!(
    JOB_BATCH_CANCEL,
    JobsBatchCancel,
    Post,
    "/v2/job-batches/{id}/cancel",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobBatchSummary,
    access = AccessClass::Jobs
);
declare_route!(JOB_OUTPUT_ROOTS, JobsOutputRoots, Get, "/v1/job-output-roots", body = (), response = Vec<JobOutputRootSummary>, access = AccessClass::Read);
// External publishers call this after atomically replacing dataset pixels.
declare_route!(
    INVALIDATE_DATASET,
    InvalidateDataset,
    Post,
    "/v1/datasets/{dataset}/invalidate",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = DatasetVersion,
    access = AccessClass::Write
);

declare_route!(LIST_PLATES, ListPlates, Get, "/v1/plates",
        body = (), response = Vec<PlateListEntry>, access = AccessClass::Read);
declare_route!(
    GET_PLATE,
    GetPlate,
    Get,
    "/v1/plates/{id}",
    path_params = PlatePath,
    query = NoParameters,
    body = (),
    response = PlateDetail,
    access = AccessClass::Read
);
declare_route!(
    OBJECT_GATE_PLOT,
    ObjectGatePlot,
    Post,
    "/v1/datasets/{dataset}/objects/{objects}/gate/plot",
    path_params = DatasetObjectsPath,
    query = NoParameters,
    body = GatePlotRequest,
    response = GatePlotResponse,
    access = AccessClass::Read
);
declare_route!(
    OBJECT_GATE_EVALUATE,
    ObjectGateEvaluate,
    Post,
    "/v1/datasets/{dataset}/objects/{objects}/gate/evaluate",
    path_params = DatasetObjectsPath,
    query = NoParameters,
    body = GateEvaluateRequest,
    response = GateEvaluateResponse,
    access = AccessClass::Read
);
declare_route!(
    OBJECT_REVIEW_FROM_GATE,
    ObjectReviewFromGate,
    Post,
    "/v1/datasets/{dataset}/objects/{objects}/review/from-gate",
    path_params = DatasetObjectsPath,
    query = NoParameters,
    body = GateReviewMutation,
    response = ReviewSummary,
    access = AccessClass::Write
);
#[derive(Clone, Copy, Debug, Default)]
pub struct ObjectExport;
impl RouteContract for ObjectExport {
    type Path = DatasetObjectsPath;
    type HandlerPath = DatasetObjectsPath;
    type Query = NoParameters;
    type Body = ExportRequest;
    type Response = Vec<u8>;
    type Error = ApiProblem;
    const METHOD: HttpMethod = HttpMethod::Post;
    const PATH: &'static str = "/v1/datasets/{dataset}/objects/{objects}/export";
    const OPERATION_ID: &'static str = "OBJECT_EXPORT";
    const MARKER: &'static str = "ObjectExport";
    const ACCESS: AccessClass = AccessClass::Read;
    const RESPONSE_CONTENT: WireContentType = WireContentType::Binary("text/csv; charset=utf-8");
}
impl PostRouteContract for ObjectExport {}
#[cfg(not(target_arch = "wasm32"))]
inventory::submit! { route_inventory_entry::<ObjectExport>() }
pub const OBJECT_EXPORT: Endpoint<ExportRequest, Vec<u8>> =
    Endpoint::new(HttpMethod::Post, ObjectExport::PATH);

#[derive(Clone, Copy, Debug, Default)]
pub struct RenderFrame;
impl RouteContract for RenderFrame {
    type Path = NoParameters;
    type HandlerPath = NoParameters;
    type Query = NoParameters;
    type Body = FrameRequest;
    type Response = Vec<u8>;
    type Error = ApiProblem;
    const METHOD: HttpMethod = HttpMethod::Post;
    const PATH: &'static str = "/v1/frame";
    const OPERATION_ID: &'static str = "RENDER_FRAME";
    const MARKER: &'static str = "RenderFrame";
    const ACCESS: AccessClass = AccessClass::Read;
    const RESPONSE_CONTENT: WireContentType = WireContentType::Binary("image/*");
}
impl PostRouteContract for RenderFrame {}
#[cfg(not(target_arch = "wasm32"))]
inventory::submit! { route_inventory_entry::<RenderFrame>() }
pub const RENDER_FRAME: Endpoint<FrameRequest, Vec<u8>> =
    Endpoint::new(HttpMethod::Post, RenderFrame::PATH);

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSocket;
impl RouteContract for FrameSocket {
    type Path = NoParameters;
    type HandlerPath = NoParameters;
    type Query = NoParameters;
    type Body = newvolim_protocol::FrameSocketRequest;
    type Response = BinaryVolumeFrame;
    type Error = ApiProblem;
    const METHOD: HttpMethod = HttpMethod::Get;
    const PATH: &'static str = "/v1/frames";
    const OPERATION_ID: &'static str = "FRAME_SOCKET";
    const MARKER: &'static str = "FrameSocket";
    const ACCESS: AccessClass = AccessClass::Read;
    const REQUEST_CONTENT: WireContentType = WireContentType::WebSocket;
    const RESPONSE_CONTENT: WireContentType = WireContentType::WebSocket;
}
impl GetRouteContract for FrameSocket {}
#[cfg(not(target_arch = "wasm32"))]
inventory::submit! { route_inventory_entry::<FrameSocket>() }
impl WebSocketRouteContract for FrameSocket {
    type ClientTextMessage = newvolim_protocol::FrameSocketRequest;
    type ClientBinaryMessage = newvolim_protocol::FrameSocketBinaryCommand;
    type ServerTextMessage = newvolim_protocol::FrameSocketControlReply;
    type ServerBinaryMessage = BinaryVolumeFrame;
}
pub const FRAME_SOCKET: Endpoint<newvolim_protocol::FrameSocketRequest, BinaryVolumeFrame> =
    Endpoint::new(HttpMethod::Get, FrameSocket::PATH);
declare_route!(
    GET_SCENE_SETTINGS,
    GetSceneSettings,
    Get,
    "/v1/datasets/{dataset}/settings",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = SceneSettings,
    access = AccessClass::Read
);
declare_route!(
    SET_SCENE_SETTINGS,
    SetSceneSettings,
    Post,
    "/v1/datasets/{dataset}/settings",
    path_params = DatasetPath,
    query = NoParameters,
    body = SceneSettings,
    response = SceneSettings,
    access = AccessClass::View
);
declare_route!(
    SEGMENT_MAP_STATUS,
    SegmentMapStatusRoute,
    Get,
    "/v1/datasets/{dataset}/labels/{label}/segment-map",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = (),
    response = SegmentMapStatus,
    access = AccessClass::Read
);
declare_route!(
    SEGMENT_MAP_MERGE,
    SegmentMapMerge,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/merge",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = SegmentMergeRequest,
    response = SegmentMapEditResponse,
    access = AccessClass::Write
);
declare_route!(
    SEGMENT_MAP_UNDO,
    SegmentMapUndo,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/undo",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = SegmentUndoRequest,
    response = SegmentMapEditResponse,
    access = AccessClass::Write
);
declare_route!(
    SEGMENT_MAP_REDO,
    SegmentMapRedo,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/redo",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = SegmentUndoRequest,
    response = SegmentMapEditResponse,
    access = AccessClass::Write
);
declare_route!(
    SEGMENT_MAP_SPLIT,
    SegmentMapSplit,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/split",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = SegmentSplitRequest,
    response = SegmentSplitResponse,
    access = AccessClass::Write
);
declare_route!(
    SEGMENT_MAP_DETACH,
    SegmentMapDetach,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/detach",
    path_params = DatasetLabelPath,
    query = NoParameters,
    body = SegmentDetachRequest,
    response = SegmentMapEditResponse,
    access = AccessClass::Write
);
declare_route!(
    SEGMENT_INFO,
    SegmentInfoRoute,
    Get,
    "/v1/datasets/{dataset}/labels/{label}/segment-map/segments/{segment}",
    path_params = DatasetLabelSegmentPath,
    query = NoParameters,
    body = (),
    response = SegmentInfo,
    access = AccessClass::Read
);

declare_route!(
    TRACKING_TRACK,
    TrackingTrack,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/tracks/{track}",
    path_params = DatasetTrackPath,
    query = NoParameters,
    body = (),
    response = TrackDetail,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_LINEAGE,
    TrackingLineage,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/lineage/{track}",
    path_params = DatasetTrackPath,
    query = TrackingLineageQuery,
    body = (),
    response = LineageResponse,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_OVERVIEW, TrackingOverview, Get,
    "/v1/datasets/{dataset}/tracking/{objects}/overview",
    path_params = DatasetTrackingPath, query = TrackingOverviewQuery, body = (),
    response = Vec<LineageComponent>, access = AccessClass::Read
);
declare_route!(
    TRACKING_ANNOTATIONS,
    TrackingAnnotations,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/annotations",
    path_params = DatasetTrackingPath,
    query = NoParameters,
    body = (),
    response = LineageAnnotationSnapshot,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_ANNOTATIONS_MUTATE,
    TrackingAnnotationsMutate,
    Patch,
    "/v1/datasets/{dataset}/tracking/{objects}/annotations",
    path_params = DatasetTrackingPath,
    query = NoParameters,
    body = LineageAnnotationMutation,
    response = LineageAnnotationSnapshot,
    access = AccessClass::Write
);
declare_route!(
    TRACKING_RESOLVE,
    TrackingResolve,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/resolve/{id}",
    path_params = DatasetTrackingObjectPath,
    query = NoParameters,
    body = (),
    response = ResolvedTrackingObject,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_TRAILS,
    TrackingTrails,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/trails",
    path_params = DatasetTrackingPath,
    query = TrackingTrailsQuery,
    body = (),
    response = TrailsResponse,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_SERIES, TrackingSeries, Get,
    "/v1/datasets/{dataset}/tracking/{objects}/series",
    path_params = DatasetTrackingPath, query = TrackingSeriesQuery, body = (),
    response = Vec<TrackSeries>, access = AccessClass::Read
);
declare_route!(
    TRACKING_SERIES_BATCH, TrackingSeriesBatch, Post,
    "/v1/datasets/{dataset}/tracking/{objects}/series-batch",
    path_params = DatasetTrackingPath, query = NoParameters, body = TrackingSeriesBatchRequest,
    response = Vec<FeatureSeries>, access = AccessClass::Read
);
declare_route!(
    TRACKING_BAND,
    TrackingBand,
    Get,
    "/v1/datasets/{dataset}/tracking/{objects}/band",
    path_params = DatasetTrackingPath,
    query = TrackingBandQuery,
    body = (),
    response = BandResponse,
    access = AccessClass::Read
);
declare_route!(
    TRACKING_EDITS,
    TrackingEdits,
    Post,
    "/v1/datasets/{dataset}/tracking/{objects}/edits",
    path_params = DatasetTrackingPath,
    query = NoParameters,
    body = TrackingEditRequest,
    response = TrackingEditResponse,
    access = AccessClass::Write
);

// Named contracts for the job-control and catalogue surface.  These keep the historical
// marker names while replacing their former byte/map compatibility codecs with the exact
// path, query, body and response types consumed by the server handlers.
declare_route!(MODELS_LIST, ModelsList, Get, "/v1/models",
        body = (), response = Vec<SegmentationModelRevision>, access = AccessClass::Read);
declare_route!(MODELS_ALIAS_SET, ModelsAliasSet, Post, "/v1/model-aliases",
        body = ModelAliasRequest, response = Vec<SegmentationModelRevision>, access = AccessClass::Write);
declare_route!(MODELS_ARCHIVE_SET, ModelsArchiveSet, Post,
        "/v1/models/{modelId}/revisions/{revisionId}/archive",
        path_params = ModelRevisionPath, query = NoParameters, body = ModelArchiveRequest,
        response = Vec<SegmentationModelRevision>, access = AccessClass::Write);
declare_route!(
    DATASETS_SCAN_STATUS,
    DatasetsScanStatus,
    Get,
    "/v1/datasets/rescan",
    body = (),
    response = newvolim_protocol::CatalogScanStatus,
    access = AccessClass::Read
);
declare_route!(
    DATASETS_RESCAN,
    DatasetsRescan,
    Post,
    "/v1/datasets/rescan",
    path_params = NoParameters,
    query = CatalogRescanQuery,
    body = (),
    response = newvolim_protocol::CatalogScanStatus,
    access = AccessClass::Write
);
declare_route!(COLLECTIONS_RESCAN, CollectionsRescan, Post,
        "/v1/collections/rescan", body = (), response = Vec<CollectionSummary>,
        access = AccessClass::Write);
declare_route!(
    COLLECTIONS_EMBEDDING,
    CollectionsEmbedding,
    Get,
    "/v1/collections/{id}/embeddings/{embeddingId}",
    path_params = CollectionEmbeddingPath,
    query = EmbeddingLimitQuery,
    body = (),
    response = EmbeddingSample,
    access = AccessClass::Read
);
declare_route!(
    COLLECTIONS_QUERY_EMBEDDING,
    CollectionsQueryEmbedding,
    Post,
    "/v1/collections/{id}/query/embedding",
    path_params = CollectionPath,
    query = NoParameters,
    body = CollectionEmbeddingQuery,
    response = EmbeddingSample,
    access = AccessClass::Read
);
declare_transport_route!(CollectionsQueryEmbeddingColumnar, Post,
        "/v1/collections/{id}/query/embedding-columnar", path_params = CollectionPath,
        query = NoParameters, body = CollectionEmbeddingQuery, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary(newvolim_protocol::EMBEDDING_COLUMNAR_CONTENT_TYPE));
declare_route!(
    COLLECTIONS_QUERY_HISTOGRAM,
    CollectionsQueryHistogram,
    Post,
    "/v1/collections/{id}/query/histogram",
    path_params = CollectionPath,
    query = NoParameters,
    body = CollectionHistogramRequest,
    response = CollectionHistogram,
    access = AccessClass::Read
);
declare_route!(COLLECTIONS_LOOKUP_OBJECTS, CollectionsLookupObjects, Post,
        "/v1/collections/{id}/query/objects", path_params = CollectionPath,
        query = NoParameters, body = ObservationLookupRequest, response = Vec<LocatedObject>,
        access = AccessClass::Read);
declare_route!(
    JOBS_DRAFT_DELETE,
    JobsDraftsDelete,
    Delete,
    "/v2/job-launch-drafts/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Jobs
);
declare_route!(
    UPLOADS_CREATE,
    UploadsCreate,
    Post,
    "/v1/uploads",
    path_params = NoParameters,
    query = NoParameters,
    body = UploadCreateRequest,
    response = UploadSessionSummary,
    access = AccessClass::Jobs
);
declare_route!(
    UPLOADS_STATUS,
    UploadsStatus,
    Get,
    "/v1/uploads/{id}",
    path_params = UploadPath,
    query = NoParameters,
    body = (),
    response = UploadSessionSummary,
    access = AccessClass::Read
);
declare_route!(
    UPLOADS_DELETE,
    UploadsDelete,
    Delete,
    "/v1/uploads/{id}",
    path_params = UploadPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Jobs
);
declare_route!(
    UPLOADS_COMPLETE,
    UploadsComplete,
    Post,
    "/v1/uploads/{id}/complete",
    path_params = UploadPath,
    query = NoParameters,
    body = (),
    response = UploadSessionSummary,
    access = AccessClass::Jobs
);
declare_route!(JOBS_CLEAR_COMPLETED, JobsClearCompleted, Delete,
        "/v1/jobs/completed", path_params = NoParameters, query = NoParameters, body = (),
        response = Vec<String>, access = AccessClass::Jobs);
declare_route!(
    JOBS_CLEAR,
    JobsClear,
    Delete,
    "/v1/jobs/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Jobs
);
declare_route!(JOBS_PROGRESS, JobsProgress, Get, "/v1/jobs/{id}/progress",
        path_params = JobPath, query = NoParameters, body = (),
        response = Option<JobRunProgress>, access = AccessClass::Read);
declare_route!(
    JOBS_EVENTS,
    JobsEvents,
    Get,
    "/v1/jobs/{id}/events",
    path_params = JobPath,
    query = JobEventsQuery,
    body = (),
    response = JobEventPage,
    access = AccessClass::Read
);
declare_route!(
    JOBS_STDOUT,
    JobsStdout,
    Get,
    "/v1/jobs/{id}/stdout",
    path_params = JobPath,
    query = JobLogQuery,
    body = (),
    response = JobLogSlice,
    access = AccessClass::Read
);
declare_route!(
    JOBS_STDERR,
    JobsStderr,
    Get,
    "/v1/jobs/{id}/stderr",
    path_params = JobPath,
    query = JobLogQuery,
    body = (),
    response = JobLogSlice,
    access = AccessClass::Read
);
declare_route!(
    JOBS_CANCEL,
    JobsCancel,
    Post,
    "/v1/jobs/{id}/cancel",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_PAUSE,
    JobsPause,
    Post,
    "/v1/jobs/{id}/pause",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_RESUME,
    JobsResume,
    Post,
    "/v1/jobs/{id}/resume",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_APPROVE,
    JobsApprove,
    Post,
    "/v1/jobs/{id}/approve",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_REJECT,
    JobsReject,
    Post,
    "/v1/jobs/{id}/reject",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_PREVIEW,
    JobsPreview,
    Get,
    "/v1/jobs/{id}/preview",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobLabelPreviewSummary,
    access = AccessClass::Read
);
declare_route!(
    JOBS_RETRY_CLEANUP,
    JobsRetryCleanup,
    Post,
    "/v1/jobs/{id}/retry-cleanup",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);
declare_route!(
    JOBS_RETRY,
    JobsRetry,
    Post,
    "/v1/jobs/{id}/retry",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = JobSummary,
    access = AccessClass::Jobs
);

declare_route!(
    VESSEL_TRACING_PREVIEW,
    VesselTracingPreview,
    Post,
    "/v1/datasets/{dataset}/vessel-tracing/preview",
    path_params = DatasetPath,
    query = NoParameters,
    body = VesselTracingPreviewRequest,
    response = newvolim_protocol::TraceGraphData,
    access = AccessClass::Read
);
declare_route!(
    ANNOTATION_SNAPSHOT_GET,
    AnnotationSnapshotsGet,
    Get,
    "/v1/annotation-snapshots/{id}",
    path_params = JobPath,
    query = NoParameters,
    body = (),
    response = newvolim_protocol::AnnotationSnapshot,
    access = AccessClass::Read
);
declare_transport_route!(ModelsPreviewArtifact, Get,
        "/v1/models/{modelId}/revisions/{revisionId}/artifacts/{role}",
        path_params = ModelArtifactPath, query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/*"));
declare_transport_route!(CollectionsObjectCrop, Get,
        "/v1/collections/{id}/object-crop", path_params = CollectionPath,
        query = CollectionObjectCropQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
declare_transport_route!(UploadsAppend, Put,
        "/v1/uploads/{id}/files/{index}", path_params = UploadChunkPath,
        query = UploadOffsetQuery, body = Vec<u8>, response = UploadSessionSummary,
        access = AccessClass::Jobs,
        request_content = WireContentType::Binary("application/octet-stream"),
        response_content = WireContentType::Json);

declare_route!(
    PORTABLE_PLAN,
    PortablePlan,
    Post,
    "/v1/datasets/{dataset}/portable/plan",
    path_params = DatasetPath,
    query = NoParameters,
    body = ScenePlanRequest,
    response = ScenePlan,
    access = AccessClass::Read
);
declare_route!(
    PORTABLE_SOURCE_PLAN,
    PortableSourcePlan,
    Post,
    "/v1/datasets/{dataset}/portable/source-plan",
    path_params = DatasetPath,
    query = NoParameters,
    body = ScenePlanRequest,
    response = SourcePlan,
    access = AccessClass::Read
);
declare_transport_route!(PortableChunks, Post,
        "/v1/datasets/{dataset}/portable/chunks", path_params = DatasetPath,
        query = NoParameters, body = SceneChunksRequest, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
declare_transport_route!(PortableSourceChunks, Post,
        "/v1/datasets/{dataset}/portable/source-chunks", path_params = DatasetPath,
        query = NoParameters, body = SourcePlaneChunksRequest, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
/// Content address of a batch of source-plane chunks: the canonical dataset ID, the dataset's
/// URL-safe source revision ([`newvolim_protocol::source_content_revision`]),
/// pyramid level, source channel, the index on the array's own T axis, plane and source-level cut.
/// Nothing names a view session or layer instance.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetSourceContentChunksPath {
    pub dataset: String,
    pub revision: String,
    pub level: u32,
    pub channel: u32,
    pub timepoint: u32,
    pub plane: String,
    pub cut: u32,
}

// Stateless, immutable source-plane chunks. Same RZC1 reply as `PortableSourceChunks`; the
// response is `Cache-Control: private, max-age=31536000, immutable` with a strong ETag. A
// revision other than the dataset's current one is 409; an unknown dataset is 404.
declare_transport_route!(PortableSourceContentChunks, Get,
        "/v1/datasets/{dataset}/content/{revision}/source-chunks/{level}/{channel}/{timepoint}/{plane}/{cut}",
        path_params = DatasetSourceContentChunksPath,
        query = SourceContentChunksQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
declare_route!(
    PORTABLE_SOURCE_STREAM_RETIRE,
    PortableSourceStreamRetire,
    Delete,
    "/v1/datasets/{dataset}/portable/source-stream",
    path_params = DatasetPath,
    query = RenderStreamRetireQuery,
    body = (),
    response = NoParameters,
    access = AccessClass::Read
);
declare_transport_route!(
    JobsProjections,
    Get,
    "/v2/jobs/projections",
    path_params = NoParameters,
    query = NoParameters,
    body = (),
    response = JobProjectionEvent,
    access = AccessClass::Read,
    request_content = WireContentType::WebSocket,
    response_content = WireContentType::WebSocket
);
impl WebSocketRouteContract for JobsProjections {
    type ClientTextMessage = NoParameters;
    type ClientBinaryMessage = NoParameters;
    type ServerTextMessage = JobProjectionEvent;
    type ServerBinaryMessage = NoParameters;
}
declare_transport_route!(JobsArtifact, Get, "/v1/jobs/{id}/artifacts/{name}",
        path_params = JobArtifactPath, query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("*/*"));
declare_transport_route!(JobsPreviewTile, Get,
        "/v1/jobs/{id}/preview/tiles/xy/{level}/{tileX}/{tileY}",
        path_params = JobPreviewTilePath, query = newvolim_protocol::LabelTileQuery, body = (),
        response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
declare_transport_route!(JobsPreviewPlaneTile, Get,
        "/v1/jobs/{id}/preview/tiles/{plane}/{level}/{cut}/{tileU}/{tileV}",
        path_params = JobPreviewPlaneTilePath, query = newvolim_protocol::LabelTileQuery, body = (),
        response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));

declare_compat_json_route!(AnnotationSnapshotsList, Get,
        "/v1/datasets/{dataset}/annotation-snapshots", path_params = DatasetPath,
        handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::AnnotationSnapshotSummary>, access = AccessClass::Read);
declare_compat_json_route!(
    AnnotationSnapshotsCreate,
    Post,
    "/v1/datasets/{dataset}/annotation-snapshots",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::AnnotationSnapshotCreate,
    response = newvolim_protocol::AnnotationSnapshot,
    access = AccessClass::Write
);
declare_compat_json_route!(MoviesList, Get, "/v1/datasets/{dataset}/movies",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::MovieProjectSummary>, access = AccessClass::Read);
declare_compat_json_route!(
    MoviesCreate,
    Post,
    "/v1/datasets/{dataset}/movies",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::MovieProjectCreate,
    response = newvolim_protocol::MovieProject,
    access = AccessClass::Write
);
declare_compat_json_route!(
    MoviesGet,
    Get,
    "/v1/datasets/{dataset}/movies/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::MovieProject,
    access = AccessClass::Read
);
declare_compat_json_route!(
    MoviesUpdate,
    Put,
    "/v1/datasets/{dataset}/movies/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::MovieProjectUpdate,
    response = newvolim_protocol::MovieProject,
    access = AccessClass::Write
);
declare_compat_json_route!(
    MoviesDelete,
    Delete,
    "/v1/datasets/{dataset}/movies/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);
declare_compat_transport_route!(MoviesThumbnail, Get,
        "/v1/datasets/{dataset}/movies/{id}/keyframes/{keyframe}/thumbnail",
        path_params = DatasetMovieKeyframePath, handler_path = (String, String, String),
        query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));

declare_compat_json_route!(BookmarksList, Get, "/v1/datasets/{dataset}/bookmarks",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::BookmarkSummary>, access = AccessClass::Read);
declare_compat_json_route!(
    BookmarksCreate,
    Post,
    "/v1/datasets/{dataset}/bookmarks",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::BookmarkCreate,
    response = newvolim_protocol::Bookmark,
    access = AccessClass::View
);
declare_compat_json_route!(
    BookmarksGet,
    Get,
    "/v1/datasets/{dataset}/bookmarks/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::Bookmark,
    access = AccessClass::Read
);
declare_compat_json_route!(
    BookmarksUpdate,
    Put,
    "/v1/datasets/{dataset}/bookmarks/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::BookmarkUpdate,
    response = newvolim_protocol::Bookmark,
    access = AccessClass::View
);
declare_compat_json_route!(
    BookmarksDelete,
    Delete,
    "/v1/datasets/{dataset}/bookmarks/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::View
);
declare_compat_json_route!(
    BookmarksShare,
    Post,
    "/v1/datasets/{dataset}/bookmarks/{id}/shares",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::ShareLink,
    access = AccessClass::View
);
declare_compat_json_route!(
    SharedViewsCreate,
    Post,
    "/v1/datasets/{dataset}/shared-views",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::ShareCurrentView,
    response = newvolim_protocol::ShareLink,
    access = AccessClass::View
);
declare_compat_json_route!(SharedViewsList, Get, "/v1/datasets/{dataset}/shared-views",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::SharedViewSummary>, access = AccessClass::Read);
declare_compat_json_route!(
    SharedViewsGet,
    Get,
    "/v1/shared-views/{token}",
    path_params = TokenPath,
    handler_path = String,
    query = NoParameters,
    body = (),
    response = newvolim_protocol::SharedView,
    access = AccessClass::Read
);
declare_compat_json_route!(
    SharedViewsRevoke,
    Delete,
    "/v1/shared-views/{token}",
    path_params = TokenPath,
    handler_path = String,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::View
);

declare_compat_json_route!(SamWorkAreaList, Get, "/v1/datasets/{dataset}/sam/work-areas",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::SamWorkArea>, access = AccessClass::Read);
declare_compat_json_route!(
    SamWorkAreaCreate,
    Post,
    "/v1/datasets/{dataset}/sam/work-areas",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::SamWorkAreaCreate,
    response = newvolim_protocol::SamWorkArea,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamWorkAreaRead,
    Get,
    "/v1/datasets/{dataset}/sam/work-areas/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::SamWorkArea,
    access = AccessClass::Read
);
declare_compat_json_route!(
    SamWorkAreaEdit,
    Patch,
    "/v1/datasets/{dataset}/sam/work-areas/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::SamWorkAreaUpdate,
    response = newvolim_protocol::SamWorkArea,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamWorkAreaDelete,
    Delete,
    "/v1/datasets/{dataset}/sam/work-areas/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamWorkAreaClear,
    Delete,
    "/v1/datasets/{dataset}/sam/work-areas/{id}/prompts",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::SamWorkArea,
    access = AccessClass::Write
);
declare_compat_transport_route!(SamWorkAreaPreview, Get,
        "/v1/datasets/{dataset}/sam/work-areas/{id}/preview", path_params = DatasetItemPath,
        handler_path = (String, String), query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary(newvolim_protocol::SAM_PREVIEW_BINARY_CONTENT_TYPE));
declare_compat_json_route!(
    SamMaskSessionCreate,
    Post,
    "/v1/datasets/{dataset}/sam/mask-sessions",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::SamMaskSessionCreate,
    response = newvolim_protocol::SamMaskSessionState,
    access = AccessClass::Write
);
declare_compat_transport_route!(SamMaskSessionEdit, Patch,
        "/v1/datasets/{dataset}/sam/mask-sessions/{id}", path_params = DatasetItemPath,
        handler_path = (String, String), query = NoParameters, body = Vec<u8>,
        response = newvolim_protocol::SamMaskSessionState, access = AccessClass::Write,
        request_content = WireContentType::Binary("application/octet-stream"),
        response_content = WireContentType::Json);
declare_compat_json_route!(
    SamMaskSessionDelete,
    Delete,
    "/v1/datasets/{dataset}/sam/mask-sessions/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamAccept,
    Post,
    "/v1/datasets/{dataset}/sam/accept",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::SamAcceptRequest,
    response = newvolim_protocol::SamAcceptResponse,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamPropagationStart,
    Post,
    "/v1/datasets/{dataset}/sam/propagations",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::SamPropagationRequest,
    response = newvolim_protocol::SamPropagationStatus,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamPropagationStatus,
    Get,
    "/v1/datasets/{dataset}/sam/propagations/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::SamPropagationStatus,
    access = AccessClass::Read
);
declare_compat_json_route!(
    SamPropagationCancel,
    Delete,
    "/v1/datasets/{dataset}/sam/propagations/{id}",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::SamPropagationStatus,
    access = AccessClass::Write
);
declare_compat_transport_route!(SamPropagationSlice, Get,
        "/v1/datasets/{dataset}/sam/propagations/{id}/slices/{z}",
        path_params = DatasetPropagationSlicePath, handler_path = (String, String, u32),
        query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary(newvolim_protocol::SAM_PREVIEW_BINARY_CONTENT_TYPE));
declare_compat_json_route!(
    SamPropagationCorrect,
    Post,
    "/v1/datasets/{dataset}/sam/propagations/{id}/correct",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::SamPropagationCorrection,
    response = newvolim_protocol::SamPropagationStatus,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SamPropagationCommit,
    Post,
    "/v1/datasets/{dataset}/sam/propagations/{id}/commit",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::SamPropagationCommitRequest,
    response = newvolim_protocol::SamAcceptResponse,
    access = AccessClass::Write
);
declare_compat_transport_route!(SamPreview, Post, "/v1/datasets/{dataset}/sam/preview",
        path_params = DatasetPath, handler_path = String, query = NoParameters,
        body = newvolim_protocol::SamPreviewRequest, response = Vec<u8>, access = AccessClass::Write,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary(newvolim_protocol::SAM_PREVIEW_BINARY_CONTENT_TYPE));

declare_compat_json_route!(
    DatasetImageDescriptor,
    Get,
    "/v1/datasets/{dataset}/image",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = (),
    response = newvolim_protocol::DatasetImageDescriptor,
    access = AccessClass::Read
);
/// Batched, cheap presence check for source labels and object tables of several datasets.
/// It inspects only directory listings and small metadata files, never table or pixel data, so
/// a view with many image instances can decide which layer cards offer a labels/objects
/// section without fetching one full feature manifest per instance.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceFeaturePresenceRequest {
    pub datasets: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceFeaturePresence {
    #[serde(default)]
    pub labels: bool,
    #[serde(default)]
    pub objects: bool,
}

/// Presence per requested dataset locator. Locators that cannot be resolved are omitted.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceFeaturePresenceResponse {
    #[serde(default)]
    pub datasets: std::collections::BTreeMap<String, SourceFeaturePresence>,
}

declare_route!(
    DATASET_FEATURE_PRESENCE,
    DatasetFeaturePresence,
    Post,
    "/v1/features/presence",
    body = SourceFeaturePresenceRequest,
    response = SourceFeaturePresenceResponse,
    access = AccessClass::Read
);
declare_compat_json_route!(
    DatasetFeatures,
    Get,
    "/v1/datasets/{dataset}/features",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = (),
    response = newvolim_protocol::FeatureManifest,
    access = AccessClass::Read
);
declare_compat_json_route!(
    LabelsValue,
    Get,
    "/v1/datasets/{dataset}/labels/{label}/value",
    path_params = DatasetLabelPath,
    handler_path = (String, String),
    query = LabelValueQuery,
    body = (),
    response = newvolim_protocol::LabelInspection,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectsQuery,
    Get,
    "/v1/datasets/{dataset}/objects/{objects}",
    path_params = DatasetObjectsPath,
    handler_path = (String, String),
    query = newvolim_protocol::ObjectsQuery,
    body = (),
    response = newvolim_protocol::ObjectQueryResult,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectCategories,
    Get,
    "/v1/datasets/{dataset}/objects/{objects}/categories",
    path_params = DatasetObjectsPath,
    handler_path = (String, String),
    query = newvolim_protocol::CategorySearch,
    body = (),
    response = Vec<newvolim_protocol::CategoryValue>,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectsRow,
    Get,
    "/v1/datasets/{dataset}/objects/{objects}/rows/{row}",
    path_params = DatasetObjectRowPath,
    handler_path = (String, String, usize),
    query = NoParameters,
    body = (),
    response = serde_json::Value,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectsItem,
    Get,
    "/v1/datasets/{dataset}/objects/{objects}/items/{id}",
    path_params = DatasetObjectItemPath,
    handler_path = (String, String, u64),
    query = NoParameters,
    body = (),
    response = serde_json::Value,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectsReview,
    Get,
    "/v1/datasets/{dataset}/objects/{objects}/review",
    path_params = DatasetObjectsPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::ReviewSummary,
    access = AccessClass::Read
);
declare_compat_json_route!(
    ObjectsReviewEdit,
    Patch,
    "/v1/datasets/{dataset}/objects/{objects}/review",
    path_params = DatasetObjectsPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::ReviewMutation,
    response = newvolim_protocol::ReviewSummary,
    access = AccessClass::Write
);
declare_compat_json_route!(
    LabelsReview,
    Get,
    "/v1/datasets/{dataset}/labels/{label}/review",
    path_params = DatasetLabelPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::ReviewSummary,
    access = AccessClass::Read
);
declare_compat_json_route!(
    LabelsReviewEdit,
    Patch,
    "/v1/datasets/{dataset}/labels/{label}/review",
    path_params = DatasetLabelPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::ReviewMutation,
    response = newvolim_protocol::ReviewSummary,
    access = AccessClass::Write
);
declare_compat_json_route!(
    LabelsReviewItem,
    Get,
    "/v1/datasets/{dataset}/labels/{label}/review/{id}",
    path_params = DatasetLabelItemPath,
    handler_path = (String, String, u64),
    query = NoParameters,
    body = (),
    response = serde_json::Value,
    access = AccessClass::Read
);
declare_compat_json_route!(
    LabelsSurfacePaint,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/surface-paint",
    path_params = DatasetLabelPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::LabelSurfacePaintRequest,
    response = newvolim_protocol::LabelPaintResponse,
    access = AccessClass::Write
);
declare_compat_json_route!(
    LabelsCreate,
    Post,
    "/v1/datasets/{dataset}/labels",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = newvolim_protocol::LabelLayerCreateRequest,
    response = newvolim_protocol::LabelSummary,
    access = AccessClass::Write
);
declare_compat_json_route!(
    LabelsPaint,
    Post,
    "/v1/datasets/{dataset}/labels/{label}/paint",
    path_params = DatasetLabelPath,
    handler_path = (String, String),
    query = NoParameters,
    body = newvolim_protocol::LabelPaintRequest,
    response = newvolim_protocol::LabelPaintResponse,
    access = AccessClass::Write
);
declare_compat_json_route!(
    SegmentationsTrash,
    Delete,
    "/v1/datasets/{dataset}/segmentations/{name}",
    path_params = DatasetSegmentationPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::TrashEntry,
    access = AccessClass::Write
);
declare_compat_json_route!(SegmentationsTrashList, Get,
        "/v1/datasets/{dataset}/segmentations/trash", path_params = DatasetPath,
        handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::TrashEntry>, access = AccessClass::Read);
declare_compat_json_route!(
    SegmentationsRestore,
    Post,
    "/v1/datasets/{dataset}/segmentations/trash/{id}/restore",
    path_params = DatasetItemPath,
    handler_path = (String, String),
    query = NoParameters,
    body = (),
    response = newvolim_protocol::TrashEntry,
    access = AccessClass::Write
);
declare_compat_json_route!(DatasetRegions, Get, "/v1/datasets/{dataset}/regions",
        path_params = DatasetPath, handler_path = String, query = RegionQuery, body = (),
        response = Vec<newvolim_protocol::RegionCount>, access = AccessClass::Read);
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpectrumQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pixel: Option<[u32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geometry: Option<serde_json::Value>,
    pub mobility: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct SpectrumResponse {
    pub pixels: usize,
    pub mz: Vec<f64>,
    pub intensity: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mobility: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wavelength: Option<Vec<f64>>,
}

declare_compat_json_route!(
    DatasetSpectrum,
    Post,
    "/v1/datasets/{dataset}/spectrum",
    path_params = DatasetPath,
    handler_path = String,
    query = NoParameters,
    body = SpectrumQuery,
    response = SpectrumResponse,
    access = AccessClass::Read
);

declare_compat_json_route!(
    DatasetPlaneProfile,
    Get,
    "/v1/datasets/{dataset}/profile/{plane}",
    path_params = DatasetPlanePath,
    handler_path = (String, String),
    query = PlaneProfileQuery,
    body = (),
    response = newvolim_protocol::LineProfile,
    access = AccessClass::Read
);

declare_compat_transport_route!(DatasetZarr, Get,
        "/v1/datasets/{dataset}/zarr/{*asset}", path_params = DatasetAssetPath,
        handler_path = (String, String), query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/*"));
declare_compat_transport_route!(DatasetsThumbnail, Get,
        "/v1/datasets/{dataset}/thumbnail", path_params = DatasetPath, handler_path = String,
        query = ThumbnailQuery, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
declare_compat_transport_route!(LabelsRawPlaneTile, Get,
        "/v1/datasets/{dataset}/labels/{label}/raw/{plane}/{level}/{cut}/{tileU}/{tileV}",
        path_params = DatasetLabelTilePath,
        handler_path = (String, String, String, usize, u32, u32, u32),
        query = newvolim_protocol::LabelTileQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));

declare_route!(DISPLAY_CHANNELS, DisplayChannels, Get,
        "/v1/datasets/{dataset}/channels", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<LayerChannelSummary>, access = AccessClass::Read);
declare_route!(DISPLAY_CHANNEL_EDIT, DisplayChannelEdit, Post,
        "/v1/datasets/{dataset}/channels", path_params = DatasetPath,
        query = NoParameters, body = ChannelEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DATASET_IMAGE_GROUP, DatasetImageGroup, Get,
        "/v1/datasets/{dataset}/image-group", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<GroupImage>, access = AccessClass::Read);
declare_route!(DISPLAY_LAYER_ADD, DisplayLayerAdd, Post,
        "/v1/datasets/{dataset}/layers", path_params = DatasetPath,
        query = NoParameters, body = ImageInstanceAddRequest, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_TOP_OVERLAY, DisplayTopOverlay, Put,
        "/v1/datasets/{dataset}/display/top-overlay", path_params = DatasetPath,
        query = NoParameters, body = TopOverlay, response = TopOverlayReceipt, access = AccessClass::View);
declare_route!(DISPLAY_LAYERS_STATE, DisplayLayersState, Put,
        "/v1/datasets/{dataset}/layers/state", path_params = DatasetPath,
        query = NoParameters, body = ImageInstanceDisplayStateRequest, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_REMOVE, DisplayLayerRemove, Delete,
        "/v1/datasets/{dataset}/layers/{layer}", path_params = DatasetLayerPath,
        query = NoParameters, body = (), response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_VISIBILITY, DisplayLayerVisibility, Put,
        "/v1/datasets/{dataset}/layers/{layer}/visibility", path_params = DatasetLayerPath,
        query = NoParameters, body = LayerVisibility, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_ORDER, DisplayLayerOrder, Put,
        "/v1/datasets/{dataset}/layers/{layer}/order", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstanceOrderEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_TRANSFORM, DisplayLayerTransform, Put,
        "/v1/datasets/{dataset}/layers/{layer}/transform", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstanceTransformEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_PLACEMENT, DisplayLayerPlacement, Put,
        "/v1/datasets/{dataset}/layers/{layer}/placement", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstancePlacementEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_DEFORMATION, DisplayLayerDeformation, Put,
        "/v1/datasets/{dataset}/layers/{layer}/deformation", path_params = DatasetLayerPath,
        query = NoParameters, body = LayerDeformationEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_DEFORMATION_RELOAD, DisplayLayerDeformationReload, Post,
        "/v1/datasets/{dataset}/layers/{layer}/deformation/reload", path_params = DatasetLayerPath,
        query = NoParameters, body = (), response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_route!(DISPLAY_LAYER_DEFORMATIONS, DisplayLayerDeformations, Get,
        "/v1/datasets/{dataset}/deformations", path_params = DatasetPath,
        query = NoParameters, body = (), response = LayerDeformationsResponse, access = AccessClass::Read);
declare_route!(DISPLAY_COMPARISON_RESTORE, DisplayComparisonRestore, Post,
        "/v1/datasets/{dataset}/layers/restore", path_params = DatasetPath,
        query = NoParameters, body = newvolim_protocol::ViewerSnapshot, response = Vec<LayerChannelSummary>, access = AccessClass::View);
declare_transport_route!(DisplayInstanceOverlays, Post,
        "/v1/datasets/{dataset}/instance-overlays", path_params = DatasetPath,
        query = NoParameters, body = Vec<ImageInstanceOverlays>, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
declare_transport_route!(ObjectsMarkers3d, Get,
        "/v1/datasets/{dataset}/objects-3d", path_params = DatasetPath,
        query = newvolim_protocol::ObjectMarkersQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
declare_route!(ANNOTATION_HANDLES_PROJECT, AnnotationHandlesProject, Post,
        "/v1/datasets/{dataset}/annotations/handles-project", path_params = DatasetPath,
        query = AnnotationSceneQuery, body = Vec<[f64;3]>, response = Vec<Option<[f64;3]>>, access = AccessClass::Read);
declare_route!(ANNOTATIONS_PROJECTION, AnnotationsProjection, Get,
        "/v1/datasets/{dataset}/annotations/projection", path_params = DatasetPath,
        query = AnnotationSceneQuery, body = (), response = Vec<u32>, access = AccessClass::Read);
declare_route!(
    SCENE_OBJECTS_PICK,
    SceneObjectsPick,
    Post,
    "/v1/datasets/{dataset}/scene/object-pick",
    path_params = DatasetPath,
    query = NoParameters,
    body = SceneObjectPickRequest,
    response = SceneObjectPickResponse,
    access = AccessClass::Read
);
declare_route!(
    LANDMARKS_SURFACE_PICK,
    LandmarksSurfacePick,
    Post,
    "/v1/datasets/{dataset}/landmarks/surface-pick",
    path_params = DatasetPath,
    query = NoParameters,
    body = newvolim_protocol::LandmarkSurfacePickRequest,
    response = newvolim_protocol::LandmarkSurfacePickResponse,
    access = AccessClass::Read
);
declare_route!(ANNOTATIONS_ROI_TABLES, AnnotationsRoiTables, Get,
        "/v1/datasets/{dataset}/annotations/roi-tables", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<RoiTableSummary>, access = AccessClass::Read);
declare_route!(
    ANNOTATIONS_SAVE,
    AnnotationsSave,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}/save",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = (),
    response = String,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_SAVE_TO,
    AnnotationsSaveTo,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}/save-to",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = AnnotationSaveTarget,
    response = AnnotationSaveReport,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_SAVE_ROI,
    AnnotationsSaveRoi,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}/save-roi",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = (),
    response = RoiSaveReport,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_RENEST,
    AnnotationsRenest,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}/renest",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);

declare_route!(
    ANNOTATIONS_INSTANCE_SOURCES,
    AnnotationsInstanceSources,
    Get,
    "/v1/datasets/{dataset}/annotations/instances",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = InstanceAnnotationSources,
    access = AccessClass::Read
);
declare_route!(ANNOTATIONS_INSTANCE_OWNERS, AnnotationsInstanceOwners, Get, "/v1/datasets/{dataset}/annotations/instance-owners", path_params = DatasetPath, query = InstanceAnnotationQuery, body = (), response = Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>, access = AccessClass::Read);
declare_route!(SCENE_OBJECTS_SURFACE_PICK,SceneObjectsSurfacePick,Post,
    "/v1/datasets/{dataset}/scene/objects/pick-surfaces",
    path_params=DatasetPath,query=NoParameters,body=SceneObjectPickRequest,
    response=SceneObjectSurfacePickResponse,access=AccessClass::Read);
declare_route!(
    PHYSICAL_OBJECTS_LIST,
    PhysicalObjectsList,
    Get,
    "/v1/datasets/{dataset}/physical-objects",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = PhysicalObjectDocument,
    access = AccessClass::Read
);
declare_route!(
    PHYSICAL_OBJECTS_IMPORT,
    PhysicalObjectsImport,
    Post,
    "/v1/datasets/{dataset}/physical-objects",
    path_params = DatasetPath,
    query = NoParameters,
    body = PhysicalObjectDocument,
    response = PhysicalObjectDocument,
    access = AccessClass::Write
);
declare_route!(PHYSICAL_OBJECTS_GROUP, PhysicalObjectsGroup, Post,
    "/v1/datasets/{dataset}/physical-objects/group",
    path_params=DatasetPath,query=NoParameters,body=PhysicalObjectGroupRequest,
    response=PhysicalObjectDocument,access=AccessClass::Write);
declare_route!(
    PHYSICAL_OBJECTS_CLEAR,
    PhysicalObjectsClear,
    Delete,
    "/v1/datasets/{dataset}/physical-objects",
    path_params = DatasetPath,
    query = NoParameters,
    body = (),
    response = PhysicalObjectDocument,
    access = AccessClass::Write
);
declare_route!(
    PHYSICAL_OBJECTS_DISPLAY,
    PhysicalObjectsDisplay,
    Patch,
    "/v1/datasets/{dataset}/physical-objects/{id}",
    path_params = DatasetObjectIdPath,
    query = NoParameters,
    body = PhysicalObjectDisplayEdit,
    response = PhysicalObjectDocument,
    access = AccessClass::Write
);
declare_route!(
    PHYSICAL_OBJECTS_DELETE,
    PhysicalObjectsDelete,
    Delete,
    "/v1/datasets/{dataset}/physical-objects/{id}",
    path_params = DatasetObjectIdPath,
    query = NoParameters,
    body = (),
    response = PhysicalObjectDocument,
    access = AccessClass::Write
);
declare_route!(ANNOTATIONS_LAYERS, AnnotationsLayers, Get, "/v1/datasets/{dataset}/annotations", path_params = DatasetPath, query = NoParameters, body = (), response = Vec<AnnotationLayerResponse>, access = AccessClass::Read);
declare_route!(
    ANNOTATIONS_LAYER_CREATE,
    AnnotationsLayerCreate,
    Post,
    "/v1/datasets/{dataset}/annotations",
    path_params = DatasetPath,
    query = NoParameters,
    body = newvolim_protocol::AnnotationLayerCreateRequest,
    response = AnnotationLayerResponse,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_ROI_IMPORT,
    AnnotationsRoiImport,
    Post,
    "/v1/datasets/{dataset}/annotations/roi-tables/{name}",
    path_params = DatasetNamePath,
    query = NoParameters,
    body = (),
    response = AnnotationLayerResponse,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_LAYER,
    AnnotationsLayer,
    Get,
    "/v1/datasets/{dataset}/annotations/{layer}",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = (),
    response = AnnotationLayerResponse,
    access = AccessClass::Read
);
declare_route!(
    ANNOTATIONS_ADD,
    AnnotationsAdd,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = AuthoredAnnotation,
    response = AuthoredAnnotation,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_LAYER_DELETE,
    AnnotationsLayerDelete,
    Delete,
    "/v1/datasets/{dataset}/annotations/{layer}",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);
declare_transport_route!(AnnotationsGeojsonExport, Get, "/v1/datasets/{dataset}/annotations/{layer}/geojson", path_params = DatasetLayerPath, query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json, response_content = WireContentType::Binary("application/geo+json"));
declare_transport_route!(AnnotationsGeojsonImport, Put, "/v1/datasets/{dataset}/annotations/{layer}/geojson", path_params = DatasetLayerPath, query = NoParameters, body = Vec<u8>, response = AnnotationLayerResponse, access = AccessClass::Write, request_content = WireContentType::Binary("application/geo+json"), response_content = WireContentType::Json);
declare_route!(ANNOTATIONS_STATE_REPLACE, AnnotationsStateReplace, Put, "/v1/datasets/{dataset}/annotations/{layer}/state", path_params = DatasetLayerPath, query = NoParameters, body = Vec<AuthoredAnnotation>, response = AnnotationLayerResponse, access = AccessClass::Write);
declare_route!(
    ANNOTATIONS_PROPERTIES_PATCH,
    AnnotationsPropertiesPatch,
    Patch,
    "/v1/datasets/{dataset}/annotations/{layer}/properties",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = AnnotationPropertyPatchRequest,
    response = AnnotationPropertyPatchResponse,
    access = AccessClass::Write
);
declare_route!(
    DISPLAY_ANNOTATION_VISIBILITY,
    DisplayAnnotationVisibility,
    Put,
    "/v1/datasets/{dataset}/annotations/{layer}/visibility",
    path_params = DatasetLayerPath,
    query = NoParameters,
    body = AnnotationVisibility,
    response = AnnotationLayerResponse,
    access = AccessClass::View
);
declare_route!(
    ANNOTATIONS_UPDATE,
    AnnotationsUpdate,
    Put,
    "/v1/datasets/{dataset}/annotations/{layer}/{id}",
    path_params = DatasetAnnotationPath,
    query = NoParameters,
    body = AuthoredAnnotation,
    response = AuthoredAnnotation,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_DELETE,
    AnnotationsDelete,
    Delete,
    "/v1/datasets/{dataset}/annotations/{layer}/{id}",
    path_params = DatasetAnnotationPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);
declare_route!(
    ANNOTATIONS_DETACH,
    AnnotationsDetach,
    Post,
    "/v1/datasets/{dataset}/annotations/{layer}/{id}/detach",
    path_params = DatasetAnnotationPath,
    query = NoParameters,
    body = (),
    response = NoParameters,
    access = AccessClass::Write
);

/// Iterate every route contract from the declaration-generated canonical registry.
///
/// Empty in browser (wasm32) builds: they never read it, and its link-time constructors made
/// wasm-bindgen wrap every export with `__wasm_call_ctors`, re-running all registrations on each
/// JS-to-wasm call (about a third of the UI's main-thread time during a pan).
pub fn inventory() -> impl Iterator<Item = &'static RouteInventoryEntry> {
    inventory::iter::<RouteInventoryEntry>.into_iter()
}


// Search job status routes, kept in their own file (module size limit).
include!("search_status_routes.rs");
include!("fitting_routes.rs");
