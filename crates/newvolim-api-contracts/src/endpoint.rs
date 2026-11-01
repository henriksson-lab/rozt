//! Typed HTTP endpoint descriptors shared by server and Rust clients.
//!
//! These descriptors do not prescribe a web framework. They bind method, path template, request
//! and response types, allowing route adapters and clients to migrate incrementally without a
//! second set of wire structs.

use std::marker::PhantomData;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use newvolim_protocol::{
    AccessClass, AnnotationSaveReport, AnnotationSaveTarget, AnnotationSceneQuery, ApiProblem,
    AuthSession, BandResponse, BinaryVolumeFrame, BulkImageMetadataPatchRequest,
    BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest, CatalogDirectoryList,
    CatalogMoveDatasetsRequest, ChannelEdit, CollectionEmbeddingQuery, CollectionHistogram,
    CollectionHistogramRequest, CollectionManifest, CollectionSummary, CompatibleJobDefinitions,
    CompatibleJobDefinitionsRequest, CreateJobLaunchDraftRequest, DatasetImageMetadata,
    DatasetList, DatasetVersion, EmbeddingSample, ExportRequest, FeatureSeries, FrameRequest,
    GateEvaluateRequest, GateEvaluateResponse, GatePlotRequest, GatePlotResponse,
    GateReviewMutation, GroupImage, HealthResponse, ImageInstanceAddRequest,
    ImageInstanceDisplayStateRequest, ImageInstanceOrderEdit, ImageInstanceOverlays,
    ImageInstancePlacementEdit, ImageInstanceTransformEdit, JobBatchSubmission,
    JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityRequest, JobCompatibilityResult,
    JobDefinitionSummary, JobDetail, JobEventPage, JobLabelPreviewSummary, JobLaunchDraft,
    JobLogSlice, JobOutputRootSummary, JobProjectionEvent, JobRunProgress, JobSubmission,
    JobSummary, LayerChannelSummary, LayerVisibility, LineageAnnotationMutation,
    LineageAnnotationSnapshot, LineageComponent, LineageResponse, LocatedObject, LoginRequest,
    ModelAliasRequest, ModelArchiveRequest, NoParameters, ObservationLookupRequest,
    OperationPolicy, PatchJobLaunchDraftRequest, PlateDetail, PlateListEntry,
    RenderStreamRetireQuery, ReplaceImageMetadataRequest, ResolvedTrackingObject, ReviewSummary,
    RoiSaveReport, RoiTableSummary, SceneChunksRequest, ScenePlan, ScenePlanRequest, SceneSettings,
    SegmentDetachRequest, SegmentInfo, SegmentMapEditResponse, SegmentMapStatus,
    SegmentMergeRequest, SegmentSplitRequest, SegmentSplitResponse, SegmentUndoRequest,
    SegmentationModelRevision, SourcePlan, SourcePlaneChunksRequest, TrackDetail, TrackSeries,
    TrackingBandQuery, TrackingEditRequest, TrackingEditResponse, TrackingLineageQuery,
    TrackingOverviewQuery, TrackingSeriesBatchRequest, TrackingSeriesQuery, TrackingTrailsQuery,
    TrailsResponse, UploadCreateRequest, UploadSessionSummary,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireContentType {
    Json,
    Binary(&'static str),
    WebSocket,
    EventStream,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompatibilityPolicy {
    /// Marker that owns removal of this compatibility boundary.
    pub owner: &'static str,
    /// Concrete condition after which the compatibility codec must be deleted.
    pub removal_condition: &'static str,
    pub codec_version: u16,
}

impl HttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// Complete compile-time contract for one HTTP operation. Framework and browser adapters consume
/// this trait, so path/query/body/response/error types cannot be declared independently.
pub trait RouteContract: 'static {
    type Path: Serialize + for<'de> Deserialize<'de>;
    /// Exact path type consumed by the server handler. New routes use the same named DTO as
    /// clients. A compatibility route may temporarily name its historical tuple extractor here,
    /// but both representations remain owned by this one contract declaration.
    type HandlerPath;
    /// Transport adapters add serde bounds for JSON operations. Binary/WebSocket operations use
    /// native codecs and therefore must not be forced through an invented JSON representation.
    type Query;
    type Body;
    type Response;
    type Error;

    const METHOD: HttpMethod;
    const PATH: &'static str;
    const OPERATION_ID: &'static str;
    const MARKER: &'static str;
    const ACCESS: AccessClass;
    const REQUEST_CONTENT: WireContentType = WireContentType::Json;
    const RESPONSE_CONTENT: WireContentType = WireContentType::Json;
    const COMPATIBILITY: Option<CompatibilityPolicy> = None;
}

/// Marker for operations whose complete public JSON DTO contract lives in this crate. Legacy
/// compatibility codecs deliberately do not implement this trait, so server/client adapters can
/// require a fully named contract without accidentally admitting a byte-oriented compatibility
/// operation.
pub trait TypedJsonRouteContract: RouteContract {}

pub trait GetRouteContract: RouteContract {}
pub trait PostRouteContract: RouteContract {}
pub trait PutRouteContract: RouteContract {}
pub trait PatchRouteContract: RouteContract {}
pub trait DeleteRouteContract: RouteContract {}

macro_rules! impl_method_contract {
    ($marker:ty, Get) => {
        impl GetRouteContract for $marker {}
    };
    ($marker:ty, Post) => {
        impl PostRouteContract for $marker {}
    };
    ($marker:ty, Put) => {
        impl PutRouteContract for $marker {}
    };
    ($marker:ty, Patch) => {
        impl PatchRouteContract for $marker {}
    };
    ($marker:ty, Delete) => {
        impl DeleteRouteContract for $marker {}
    };
}

/// Upgrade routes whose HTTP response is the WebSocket handshake while their associated
/// request/response types describe the messages exchanged after the upgrade.
pub trait WebSocketRouteContract: RouteContract {
    /// JSON control message sent by the browser. `NoParameters` means the
    /// connection is receive-only after the upgrade.
    type ClientTextMessage;
    /// Binary command sent by the browser. `NoParameters` means none are accepted.
    type ClientBinaryMessage;
    /// JSON control/event message emitted by the server.
    type ServerTextMessage;
    /// Binary message emitted by the server. `NoParameters` means this socket
    /// has no binary frames.
    type ServerBinaryMessage;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteInventoryEntry {
    pub method: HttpMethod,
    pub path: &'static str,
    pub operation_id: &'static str,
    pub marker: &'static str,
    pub access: AccessClass,
    pub request_content: WireContentType,
    pub response_content: WireContentType,
    pub compatibility: Option<CompatibilityPolicy>,
}

inventory::collect!(RouteInventoryEntry);

pub const fn route_inventory_entry<R: RouteContract>() -> RouteInventoryEntry {
    RouteInventoryEntry {
        method: R::METHOD,
        path: R::PATH,
        operation_id: R::OPERATION_ID,
        marker: R::MARKER,
        access: R::ACCESS,
        request_content: R::REQUEST_CONTENT,
        response_content: R::RESPONSE_CONTENT,
        compatibility: R::COMPATIBILITY,
    }
}

/// Render one browser/client path from the same template Axum registers. Missing, extra and
/// non-scalar parameters are errors rather than malformed URLs.
pub fn render_path<R: RouteContract>(path: &R::Path) -> Result<String, String> {
    let values = serde_json::to_value(path).map_err(|error| error.to_string())?;
    let values = values
        .as_object()
        .ok_or("route path parameters must serialize as an object")?;
    render_path_object::<R>(values)
}

/// Render a path from scalar name/value pairs. This is the browser adapter for compact legacy
/// contracts and shares validation and encoding with [`render_path`].
pub fn render_path_values<R: RouteContract>(values: &[(&str, &str)]) -> Result<String, String> {
    let values = values
        .iter()
        .map(|(name, value)| {
            (
                (*name).to_owned(),
                serde_json::Value::String((*value).to_owned()),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    render_path_object::<R>(&values)
}

fn render_path_object<R: RouteContract>(
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<String, String> {
    let mut output = String::new();
    let mut rest = R::PATH;
    let mut used = std::collections::BTreeSet::new();
    while let Some(open) = rest.find('{') {
        output.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or("route template has an unmatched '{'")?;
        let template_name = &after[..close];
        let name = template_name.strip_prefix('*').unwrap_or(template_name);
        let value = values
            .get(name)
            .ok_or_else(|| format!("route path parameter {name:?} is missing"))?;
        let value = match value {
            serde_json::Value::String(value) => value.clone(),
            serde_json::Value::Number(value) => value.to_string(),
            _ => return Err(format!("route path parameter {name:?} is not scalar")),
        };
        output.push_str(&percent_encode_component(&value));
        used.insert(name.to_owned());
        rest = &after[close + 1..];
    }
    output.push_str(rest);
    if let Some(extra) = values.keys().find(|name| !used.contains(*name)) {
        return Err(format!(
            "route path parameter {extra:?} is not in the template"
        ));
    }
    Ok(output)
}

fn percent_encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Declare the marker and legacy `Endpoint` constant from one source. The constant keeps existing
/// callers source-compatible while new router/client generators use `RouteContract`.
macro_rules! declare_route {
    (
        $constant:ident, $marker:ident, $method:ident, $path:literal,
        path_params = $path_params:ty, query = $query:ty,
        body = $body:ty, response = $response:ty, access = $access:expr
    ) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;

        impl RouteContract for $marker {
            type Path = $path_params;
            type HandlerPath = $path_params;
            type Query = $query;
            type Body = $body;
            type Response = $response;
            type Error = ApiProblem;

            const METHOD: HttpMethod = HttpMethod::$method;
            const PATH: &'static str = $path;
            const OPERATION_ID: &'static str = stringify!($constant);
            const MARKER: &'static str = stringify!($marker);
            const ACCESS: AccessClass = $access;
        }

        impl TypedJsonRouteContract for $marker {}
        impl_method_contract!($marker, $method);
        inventory::submit! { route_inventory_entry::<$marker>() }

        pub const $constant: Endpoint<$body, $response> = Endpoint::new(HttpMethod::$method, $path);
    };
    (
        $constant:ident, $marker:ident, $method:ident, $path:literal,
        body = $body:ty, response = $response:ty, access = $access:expr
    ) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;

        impl RouteContract for $marker {
            type Path = NoParameters;
            type HandlerPath = NoParameters;
            type Query = NoParameters;
            type Body = $body;
            type Response = $response;
            type Error = ApiProblem;

            const METHOD: HttpMethod = HttpMethod::$method;
            const PATH: &'static str = $path;
            const OPERATION_ID: &'static str = stringify!($constant);
            const MARKER: &'static str = stringify!($marker);
            const ACCESS: AccessClass = $access;
        }

        impl TypedJsonRouteContract for $marker {}
        impl_method_contract!($marker, $method);
        inventory::submit! { route_inventory_entry::<$marker>() }

        pub const $constant: Endpoint<$body, $response> = Endpoint::new(HttpMethod::$method, $path);
    };
}

macro_rules! declare_transport_route {
    (
        $marker:ident, $method:ident, $path:literal,
        path_params = $path_params:ty, query = $query:ty, body = $body:ty,
        response = $response:ty, access = $access:expr,
        request_content = $request_content:expr, response_content = $response_content:expr
    ) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;

        impl RouteContract for $marker {
            type Path = $path_params;
            type HandlerPath = $path_params;
            type Query = $query;
            type Body = $body;
            type Response = $response;
            type Error = ApiProblem;

            const METHOD: HttpMethod = HttpMethod::$method;
            const PATH: &'static str = $path;
            const OPERATION_ID: &'static str = stringify!($marker);
            const MARKER: &'static str = stringify!($marker);
            const ACCESS: AccessClass = $access;
            const REQUEST_CONTENT: WireContentType = $request_content;
            const RESPONSE_CONTENT: WireContentType = $response_content;
        }
        impl_method_contract!($marker, $method);
        inventory::submit! { route_inventory_entry::<$marker>() }
    };
}

/// Promote a historical operation to one real shared DTO contract while preserving its route
/// identity and explicit removal policy. `handler_path` records an old tuple extractor, when the
/// server has not yet migrated to the named client path DTO; it is not a second declaration.
macro_rules! declare_compat_json_route {
    (
        $marker:ident, $method:ident, $path:literal,
        path_params = $path_params:ty, handler_path = $handler_path:ty,
        query = $query:ty, body = $body:ty, response = $response:ty,
        access = $access:expr
    ) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;
        impl RouteContract for $marker {
            type Path = $path_params;
            type HandlerPath = $handler_path;
            type Query = $query;
            type Body = $body;
            type Response = $response;
            type Error = ApiProblem;
            const METHOD: HttpMethod = HttpMethod::$method;
            const PATH: &'static str = $path;
            const OPERATION_ID: &'static str = stringify!($marker);
            const MARKER: &'static str = stringify!($marker);
            const ACCESS: AccessClass = $access;
            const COMPATIBILITY: Option<CompatibilityPolicy> = Some(CompatibilityPolicy {
                owner: stringify!($marker),
                removal_condition: "handler migrated to the named client path DTO",
                codec_version: 1,
            });
        }
        impl TypedJsonRouteContract for $marker {}
        impl_method_contract!($marker, $method);
        inventory::submit! { route_inventory_entry::<$marker>() }
    };
}

macro_rules! declare_compat_transport_route {
    (
        $marker:ident, $method:ident, $path:literal,
        path_params = $path_params:ty, handler_path = $handler_path:ty,
        query = $query:ty, body = $body:ty, response = $response:ty,
        access = $access:expr, request_content = $request_content:expr,
        response_content = $response_content:expr
    ) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;
        impl RouteContract for $marker {
            type Path = $path_params;
            type HandlerPath = $handler_path;
            type Query = $query;
            type Body = $body;
            type Response = $response;
            type Error = ApiProblem;
            const METHOD: HttpMethod = HttpMethod::$method;
            const PATH: &'static str = $path;
            const OPERATION_ID: &'static str = stringify!($marker);
            const MARKER: &'static str = stringify!($marker);
            const ACCESS: AccessClass = $access;
            const REQUEST_CONTENT: WireContentType = $request_content;
            const RESPONSE_CONTENT: WireContentType = $response_content;
            const COMPATIBILITY: Option<CompatibilityPolicy> = Some(CompatibilityPolicy {
                owner: stringify!($marker),
                removal_condition: "handler migrated to the named client path DTO",
                codec_version: 1,
            });
        }
        impl_method_contract!($marker, $method);
        inventory::submit! { route_inventory_entry::<$marker>() }
    };
}

#[derive(Clone, Copy, Debug)]
pub struct Endpoint<Request, Response> {
    pub method: HttpMethod,
    /// Braced components are typed path parameters, not literal URL syntax.
    pub path: &'static str,
    marker: PhantomData<fn(Request) -> Response>,
}

impl<Request, Response> Endpoint<Request, Response> {
    pub const fn new(method: HttpMethod, path: &'static str) -> Self {
        Self {
            method,
            path,
            marker: PhantomData,
        }
    }
}

pub mod endpoints {
    use super::*;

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

    pub type QuPathAnnotation = newvolim_scene::qupath::Annotation;
    pub type AnnotationLayerResponse =
        newvolim_protocol::AnnotationLayerWire<Vec<QuPathAnnotation>>;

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
    pub struct DatasetTilePath {
        pub dataset: String,
        pub level: u32,
        pub tile_x: u32,
        pub tile_y: u32,
    }

    #[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct DatasetPlaneTilePath {
        pub dataset: String,
        pub plane: String,
        pub level: u32,
        pub cut: u32,
        pub tile_u: u32,
        pub tile_v: u32,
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

    #[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct XyTileQuery {
        pub windows: Option<String>,
        #[serde(default)]
        pub edge: Option<u32>,
        pub revision: Option<String>,
        pub recipe: Option<newvolim_protocol::QueryValueV1<newvolim_protocol::TileDisplayRecipe>>,
        #[serde(default)]
        pub t: Option<u32>,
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
        LegacyDatasetsMetadataRefresh,
        Post,
        "/v1/datasets/metadata/refresh",
        body = (),
        response = DatasetList,
        access = AccessClass::Read
    );
    declare_route!(
        DATASET_METADATA_PATCH,
        LegacyDatasetsMetadataPatch,
        Patch,
        "/v1/datasets/metadata",
        body = BulkImageMetadataPatchRequest,
        response = BulkImageMetadataPatchResponse,
        access = AccessClass::Write
    );
    declare_route!(COLLECTIONS_LIST, LegacyCollectionsList, Get, "/v1/collections", body = (), response = Vec<CollectionSummary>, access = AccessClass::Read);
    declare_route!(
        COLLECTION_GET,
        LegacyCollectionsGet,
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
        LegacyCollectionsRefreshMetadata,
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
        LegacyDatasetMetadataGet,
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
        LegacyDatasetMetadataReplace,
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
        LegacyJobsCompatibility,
        Post,
        "/v2/job-definitions/compatibility",
        body = JobCompatibilityRequest,
        response = JobCompatibilityResult,
        access = AccessClass::Read
    );
    declare_route!(
        JOB_DRAFT_GET,
        LegacyJobsDraftsGet,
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
        LegacyJobsDraftsPatch,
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
        LegacyJobsBatchGet,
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
        LegacyJobsBatchCancel,
        Post,
        "/v2/job-batches/{id}/cancel",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobBatchSummary,
        access = AccessClass::Jobs
    );
    declare_route!(JOB_OUTPUT_ROOTS, LegacyJobsOutputRoots, Get, "/v1/job-output-roots", body = (), response = Vec<JobOutputRootSummary>, access = AccessClass::Read);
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
        const RESPONSE_CONTENT: WireContentType =
            WireContentType::Binary("text/csv; charset=utf-8");
    }
    impl PostRouteContract for ObjectExport {}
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
    declare_route!(LEGACY_MODELS_LIST, LegacyModelsList, Get, "/v1/models",
        body = (), response = Vec<SegmentationModelRevision>, access = AccessClass::Read);
    declare_route!(LEGACY_MODELS_ALIAS_SET, LegacyModelsAliasSet, Post, "/v1/model-aliases",
        body = ModelAliasRequest, response = Vec<SegmentationModelRevision>, access = AccessClass::Write);
    declare_route!(LEGACY_MODELS_ARCHIVE_SET, LegacyModelsArchiveSet, Post,
        "/v1/models/{modelId}/revisions/{revisionId}/archive",
        path_params = ModelRevisionPath, query = NoParameters, body = ModelArchiveRequest,
        response = Vec<SegmentationModelRevision>, access = AccessClass::Write);
    declare_route!(
        LEGACY_DATASETS_SCAN_STATUS,
        LegacyDatasetsScanStatus,
        Get,
        "/v1/datasets/rescan",
        body = (),
        response = newvolim_protocol::CatalogScanStatus,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_DATASETS_RESCAN,
        LegacyDatasetsRescan,
        Post,
        "/v1/datasets/rescan",
        path_params = NoParameters,
        query = CatalogRescanQuery,
        body = (),
        response = newvolim_protocol::CatalogScanStatus,
        access = AccessClass::Write
    );
    declare_route!(LEGACY_COLLECTIONS_RESCAN, LegacyCollectionsRescan, Post,
        "/v1/collections/rescan", body = (), response = Vec<CollectionSummary>,
        access = AccessClass::Write);
    declare_route!(
        LEGACY_COLLECTIONS_EMBEDDING,
        LegacyCollectionsEmbedding,
        Get,
        "/v1/collections/{id}/embeddings/{embeddingId}",
        path_params = CollectionEmbeddingPath,
        query = EmbeddingLimitQuery,
        body = (),
        response = EmbeddingSample,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_COLLECTIONS_QUERY_EMBEDDING,
        LegacyCollectionsQueryEmbedding,
        Post,
        "/v1/collections/{id}/query/embedding",
        path_params = CollectionPath,
        query = NoParameters,
        body = CollectionEmbeddingQuery,
        response = EmbeddingSample,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_COLLECTIONS_QUERY_HISTOGRAM,
        LegacyCollectionsQueryHistogram,
        Post,
        "/v1/collections/{id}/query/histogram",
        path_params = CollectionPath,
        query = NoParameters,
        body = CollectionHistogramRequest,
        response = CollectionHistogram,
        access = AccessClass::Read
    );
    declare_route!(LEGACY_COLLECTIONS_LOOKUP_OBJECTS, LegacyCollectionsLookupObjects, Post,
        "/v1/collections/{id}/query/objects", path_params = CollectionPath,
        query = NoParameters, body = ObservationLookupRequest, response = Vec<LocatedObject>,
        access = AccessClass::Read);
    declare_route!(
        LEGACY_JOBS_DRAFT_DELETE,
        LegacyJobsDraftsDelete,
        Delete,
        "/v2/job-launch-drafts/{id}",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_UPLOADS_CREATE,
        LegacyUploadsCreate,
        Post,
        "/v1/uploads",
        path_params = NoParameters,
        query = NoParameters,
        body = UploadCreateRequest,
        response = UploadSessionSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_UPLOADS_STATUS,
        LegacyUploadsStatus,
        Get,
        "/v1/uploads/{id}",
        path_params = UploadPath,
        query = NoParameters,
        body = (),
        response = UploadSessionSummary,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_UPLOADS_DELETE,
        LegacyUploadsDelete,
        Delete,
        "/v1/uploads/{id}",
        path_params = UploadPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_UPLOADS_COMPLETE,
        LegacyUploadsComplete,
        Post,
        "/v1/uploads/{id}/complete",
        path_params = UploadPath,
        query = NoParameters,
        body = (),
        response = UploadSessionSummary,
        access = AccessClass::Jobs
    );
    declare_route!(LEGACY_JOBS_CLEAR_COMPLETED, LegacyJobsClearCompleted, Delete,
        "/v1/jobs/completed", path_params = NoParameters, query = NoParameters, body = (),
        response = Vec<String>, access = AccessClass::Jobs);
    declare_route!(
        LEGACY_JOBS_CLEAR,
        LegacyJobsClear,
        Delete,
        "/v1/jobs/{id}",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Jobs
    );
    declare_route!(LEGACY_JOBS_PROGRESS, LegacyJobsProgress, Get, "/v1/jobs/{id}/progress",
        path_params = JobPath, query = NoParameters, body = (),
        response = Option<JobRunProgress>, access = AccessClass::Read);
    declare_route!(
        LEGACY_JOBS_EVENTS,
        LegacyJobsEvents,
        Get,
        "/v1/jobs/{id}/events",
        path_params = JobPath,
        query = JobEventsQuery,
        body = (),
        response = JobEventPage,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_JOBS_STDOUT,
        LegacyJobsStdout,
        Get,
        "/v1/jobs/{id}/stdout",
        path_params = JobPath,
        query = JobLogQuery,
        body = (),
        response = JobLogSlice,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_JOBS_STDERR,
        LegacyJobsStderr,
        Get,
        "/v1/jobs/{id}/stderr",
        path_params = JobPath,
        query = JobLogQuery,
        body = (),
        response = JobLogSlice,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_JOBS_CANCEL,
        LegacyJobsCancel,
        Post,
        "/v1/jobs/{id}/cancel",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_PAUSE,
        LegacyJobsPause,
        Post,
        "/v1/jobs/{id}/pause",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_RESUME,
        LegacyJobsResume,
        Post,
        "/v1/jobs/{id}/resume",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_APPROVE,
        LegacyJobsApprove,
        Post,
        "/v1/jobs/{id}/approve",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_REJECT,
        LegacyJobsReject,
        Post,
        "/v1/jobs/{id}/reject",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_PREVIEW,
        LegacyJobsPreview,
        Get,
        "/v1/jobs/{id}/preview",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobLabelPreviewSummary,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_JOBS_RETRY_CLEANUP,
        LegacyJobsRetryCleanup,
        Post,
        "/v1/jobs/{id}/retry-cleanup",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );
    declare_route!(
        LEGACY_JOBS_RETRY,
        LegacyJobsRetry,
        Post,
        "/v1/jobs/{id}/retry",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = JobSummary,
        access = AccessClass::Jobs
    );

    declare_route!(
        LEGACY_VESSEL_TRACING_PREVIEW,
        LegacyVesselTracingPreview,
        Post,
        "/v1/datasets/{dataset}/vessel-tracing/preview",
        path_params = DatasetPath,
        query = NoParameters,
        body = VesselTracingPreviewRequest,
        response = newvolim_protocol::TraceGraphData,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_ANNOTATION_SNAPSHOT_GET,
        LegacyAnnotationSnapshotsGet,
        Get,
        "/v1/annotation-snapshots/{id}",
        path_params = JobPath,
        query = NoParameters,
        body = (),
        response = newvolim_protocol::AnnotationSnapshot,
        access = AccessClass::Read
    );
    declare_transport_route!(LegacyModelsPreviewArtifact, Get,
        "/v1/models/{modelId}/revisions/{revisionId}/artifacts/{role}",
        path_params = ModelArtifactPath, query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/*"));
    declare_transport_route!(LegacyCollectionsObjectCrop, Get,
        "/v1/collections/{id}/object-crop", path_params = CollectionPath,
        query = CollectionObjectCropQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_transport_route!(LegacyUploadsAppend, Put,
        "/v1/uploads/{id}/files/{index}", path_params = UploadChunkPath,
        query = UploadOffsetQuery, body = Vec<u8>, response = UploadSessionSummary,
        access = AccessClass::Jobs,
        request_content = WireContentType::Binary("application/octet-stream"),
        response_content = WireContentType::Json);

    declare_route!(
        LEGACY_PORTABLE_PLAN,
        LegacyPortablePlan,
        Post,
        "/v1/datasets/{dataset}/portable/plan",
        path_params = DatasetPath,
        query = NoParameters,
        body = ScenePlanRequest,
        response = ScenePlan,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_PORTABLE_SOURCE_PLAN,
        LegacyPortableSourcePlan,
        Post,
        "/v1/datasets/{dataset}/portable/source-plan",
        path_params = DatasetPath,
        query = NoParameters,
        body = ScenePlanRequest,
        response = SourcePlan,
        access = AccessClass::Read
    );
    declare_transport_route!(LegacyPortableChunks, Post,
        "/v1/datasets/{dataset}/portable/chunks", path_params = DatasetPath,
        query = NoParameters, body = SceneChunksRequest, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
    declare_transport_route!(LegacyPortableSourceChunks, Post,
        "/v1/datasets/{dataset}/portable/source-chunks", path_params = DatasetPath,
        query = NoParameters, body = SourcePlaneChunksRequest, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
    declare_route!(
        LEGACY_PORTABLE_SOURCE_STREAM_RETIRE,
        LegacyPortableSourceStreamRetire,
        Delete,
        "/v1/datasets/{dataset}/portable/source-stream",
        path_params = DatasetPath,
        query = RenderStreamRetireQuery,
        body = (),
        response = NoParameters,
        access = AccessClass::Read
    );
    declare_transport_route!(
        LegacyJobsProjections,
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
    impl WebSocketRouteContract for LegacyJobsProjections {
        type ClientTextMessage = NoParameters;
        type ClientBinaryMessage = NoParameters;
        type ServerTextMessage = JobProjectionEvent;
        type ServerBinaryMessage = NoParameters;
    }
    declare_transport_route!(LegacyJobsArtifact, Get, "/v1/jobs/{id}/artifacts/{name}",
        path_params = JobArtifactPath, query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("*/*"));
    declare_transport_route!(LegacyJobsPreviewTile, Get,
        "/v1/jobs/{id}/preview/tiles/xy/{level}/{tileX}/{tileY}",
        path_params = JobPreviewTilePath, query = newvolim_protocol::LabelTileQuery, body = (),
        response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_transport_route!(LegacyJobsPreviewPlaneTile, Get,
        "/v1/jobs/{id}/preview/tiles/{plane}/{level}/{cut}/{tileU}/{tileV}",
        path_params = JobPreviewPlaneTilePath, query = newvolim_protocol::LabelTileQuery, body = (),
        response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));

    declare_compat_json_route!(LegacyAnnotationSnapshotsList, Get,
        "/v1/datasets/{dataset}/annotation-snapshots", path_params = DatasetPath,
        handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::AnnotationSnapshotSummary>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacyAnnotationSnapshotsCreate,
        Post,
        "/v1/datasets/{dataset}/annotation-snapshots",
        path_params = DatasetPath,
        handler_path = String,
        query = NoParameters,
        body = newvolim_protocol::AnnotationSnapshotCreate,
        response = newvolim_protocol::AnnotationSnapshot,
        access = AccessClass::Write
    );
    declare_compat_json_route!(LegacyMoviesList, Get, "/v1/datasets/{dataset}/movies",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::MovieProjectSummary>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacyMoviesCreate,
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
        LegacyMoviesGet,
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
        LegacyMoviesUpdate,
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
        LegacyMoviesDelete,
        Delete,
        "/v1/datasets/{dataset}/movies/{id}",
        path_params = DatasetItemPath,
        handler_path = (String, String),
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Write
    );
    declare_compat_transport_route!(LegacyMoviesThumbnail, Get,
        "/v1/datasets/{dataset}/movies/{id}/keyframes/{keyframe}/thumbnail",
        path_params = DatasetMovieKeyframePath, handler_path = (String, String, String),
        query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));

    declare_compat_json_route!(LegacyBookmarksList, Get, "/v1/datasets/{dataset}/bookmarks",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::BookmarkSummary>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacyBookmarksCreate,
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
        LegacyBookmarksGet,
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
        LegacyBookmarksUpdate,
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
        LegacyBookmarksDelete,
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
        LegacyBookmarksShare,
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
        LegacySharedViewsCreate,
        Post,
        "/v1/datasets/{dataset}/shared-views",
        path_params = DatasetPath,
        handler_path = String,
        query = NoParameters,
        body = newvolim_protocol::ShareCurrentView,
        response = newvolim_protocol::ShareLink,
        access = AccessClass::View
    );
    declare_compat_json_route!(LegacySharedViewsList, Get, "/v1/datasets/{dataset}/shared-views",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::SharedViewSummary>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacySharedViewsGet,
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
        LegacySharedViewsRevoke,
        Delete,
        "/v1/shared-views/{token}",
        path_params = TokenPath,
        handler_path = String,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::View
    );

    declare_compat_json_route!(LegacySamWorkAreaList, Get, "/v1/datasets/{dataset}/sam/work-areas",
        path_params = DatasetPath, handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::SamWorkArea>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacySamWorkAreaCreate,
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
        LegacySamWorkAreaRead,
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
        LegacySamWorkAreaEdit,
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
        LegacySamWorkAreaDelete,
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
        LegacySamWorkAreaClear,
        Delete,
        "/v1/datasets/{dataset}/sam/work-areas/{id}/prompts",
        path_params = DatasetItemPath,
        handler_path = (String, String),
        query = NoParameters,
        body = (),
        response = newvolim_protocol::SamWorkArea,
        access = AccessClass::Write
    );
    declare_compat_transport_route!(LegacySamWorkAreaPreview, Get,
        "/v1/datasets/{dataset}/sam/work-areas/{id}/preview", path_params = DatasetItemPath,
        handler_path = (String, String), query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_compat_json_route!(
        LegacySamMaskSessionCreate,
        Post,
        "/v1/datasets/{dataset}/sam/mask-sessions",
        path_params = DatasetPath,
        handler_path = String,
        query = NoParameters,
        body = newvolim_protocol::SamMaskSessionCreate,
        response = newvolim_protocol::SamMaskSessionState,
        access = AccessClass::Write
    );
    declare_compat_transport_route!(LegacySamMaskSessionEdit, Patch,
        "/v1/datasets/{dataset}/sam/mask-sessions/{id}", path_params = DatasetItemPath,
        handler_path = (String, String), query = NoParameters, body = Vec<u8>,
        response = newvolim_protocol::SamMaskSessionState, access = AccessClass::Write,
        request_content = WireContentType::Binary("application/octet-stream"),
        response_content = WireContentType::Json);
    declare_compat_json_route!(
        LegacySamMaskSessionDelete,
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
        LegacySamAccept,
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
        LegacySamPropagationStart,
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
        LegacySamPropagationStatus,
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
        LegacySamPropagationCancel,
        Delete,
        "/v1/datasets/{dataset}/sam/propagations/{id}",
        path_params = DatasetItemPath,
        handler_path = (String, String),
        query = NoParameters,
        body = (),
        response = newvolim_protocol::SamPropagationStatus,
        access = AccessClass::Write
    );
    declare_compat_transport_route!(LegacySamPropagationSlice, Get,
        "/v1/datasets/{dataset}/sam/propagations/{id}/slices/{z}",
        path_params = DatasetPropagationSlicePath, handler_path = (String, String, u32),
        query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_compat_json_route!(
        LegacySamPropagationCorrect,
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
        LegacySamPropagationCommit,
        Post,
        "/v1/datasets/{dataset}/sam/propagations/{id}/commit",
        path_params = DatasetItemPath,
        handler_path = (String, String),
        query = NoParameters,
        body = newvolim_protocol::SamPropagationCommitRequest,
        response = newvolim_protocol::SamAcceptResponse,
        access = AccessClass::Write
    );
    declare_compat_transport_route!(LegacySamPreview, Post, "/v1/datasets/{dataset}/sam/preview",
        path_params = DatasetPath, handler_path = String, query = NoParameters,
        body = newvolim_protocol::SamPreviewRequest, response = Vec<u8>, access = AccessClass::Write,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));

    declare_compat_json_route!(
        LegacyDatasetImageDescriptor,
        Get,
        "/v1/datasets/{dataset}/image",
        path_params = DatasetPath,
        handler_path = String,
        query = NoParameters,
        body = (),
        response = newvolim_protocol::DatasetImageDescriptor,
        access = AccessClass::Read
    );
    declare_compat_json_route!(
        LegacyDatasetFeatures,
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
        LegacyLabelsValue,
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
        LegacyObjectsQuery,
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
        LegacyObjectsRow,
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
        LegacyObjectsItem,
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
        LegacyObjectsReview,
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
        LegacyObjectsReviewEdit,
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
        LegacyLabelsReview,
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
        LegacyLabelsReviewEdit,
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
        LegacyLabelsReviewItem,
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
        LegacyLabelsPaint,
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
        LegacySegmentationsTrash,
        Delete,
        "/v1/datasets/{dataset}/segmentations/{name}",
        path_params = DatasetSegmentationPath,
        handler_path = (String, String),
        query = NoParameters,
        body = (),
        response = newvolim_protocol::TrashEntry,
        access = AccessClass::Write
    );
    declare_compat_json_route!(LegacySegmentationsTrashList, Get,
        "/v1/datasets/{dataset}/segmentations/trash", path_params = DatasetPath,
        handler_path = String, query = NoParameters, body = (),
        response = Vec<newvolim_protocol::TrashEntry>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacySegmentationsRestore,
        Post,
        "/v1/datasets/{dataset}/segmentations/trash/{id}/restore",
        path_params = DatasetItemPath,
        handler_path = (String, String),
        query = NoParameters,
        body = (),
        response = newvolim_protocol::TrashEntry,
        access = AccessClass::Write
    );
    declare_compat_json_route!(LegacyDatasetRegions, Get, "/v1/datasets/{dataset}/regions",
        path_params = DatasetPath, handler_path = String, query = RegionQuery, body = (),
        response = Vec<newvolim_protocol::RegionCount>, access = AccessClass::Read);
    declare_compat_json_route!(
        LegacyDatasetPlaneProfile,
        Get,
        "/v1/datasets/{dataset}/profile/{plane}",
        path_params = DatasetPlanePath,
        handler_path = (String, String),
        query = PlaneProfileQuery,
        body = (),
        response = newvolim_protocol::LineProfile,
        access = AccessClass::Read
    );

    declare_compat_transport_route!(LegacyDatasetZarr, Get,
        "/v1/datasets/{dataset}/zarr/{*asset}", path_params = DatasetAssetPath,
        handler_path = (String, String), query = NoParameters, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/*"));
    declare_compat_transport_route!(LegacyDatasetTile, Get,
        "/v1/datasets/{dataset}/tiles/xy/{level}/{tileX}/{tileY}",
        path_params = DatasetTilePath, handler_path = (String, u32, u32, u32),
        query = XyTileQuery, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_compat_transport_route!(LegacyDatasetsThumbnail, Get,
        "/v1/datasets/{dataset}/thumbnail", path_params = DatasetPath, handler_path = String,
        query = ThumbnailQuery, body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_compat_transport_route!(LegacyDatasetPlaneTile, Get,
        "/v1/datasets/{dataset}/tiles/{plane}/{level}/{cut}/{tileU}/{tileV}",
        path_params = DatasetPlaneTilePath,
        handler_path = (String, String, u32, u32, u32, u32), query = XyTileQuery,
        body = (), response = Vec<u8>, access = AccessClass::Read,
        request_content = WireContentType::Json,
        response_content = WireContentType::Binary("image/png"));
    declare_compat_transport_route!(LegacyLabelsRawPlaneTile, Get,
        "/v1/datasets/{dataset}/labels/{label}/raw/{plane}/{level}/{cut}/{tileU}/{tileV}",
        path_params = DatasetLabelTilePath,
        handler_path = (String, String, String, usize, u32, u32, u32),
        query = newvolim_protocol::LabelTileQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));

    declare_route!(LEGACY_DISPLAY_CHANNELS, LegacyDisplayChannels, Get,
        "/v1/datasets/{dataset}/channels", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<LayerChannelSummary>, access = AccessClass::Read);
    declare_route!(LEGACY_DISPLAY_CHANNEL_EDIT, LegacyDisplayChannelEdit, Post,
        "/v1/datasets/{dataset}/channels", path_params = DatasetPath,
        query = NoParameters, body = ChannelEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DATASET_IMAGE_GROUP, LegacyDatasetImageGroup, Get,
        "/v1/datasets/{dataset}/image-group", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<GroupImage>, access = AccessClass::Read);
    declare_route!(LEGACY_DISPLAY_LAYER_ADD, LegacyDisplayLayerAdd, Post,
        "/v1/datasets/{dataset}/layers", path_params = DatasetPath,
        query = NoParameters, body = ImageInstanceAddRequest, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYERS_STATE, LegacyDisplayLayersState, Put,
        "/v1/datasets/{dataset}/layers/state", path_params = DatasetPath,
        query = NoParameters, body = ImageInstanceDisplayStateRequest, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYER_REMOVE, LegacyDisplayLayerRemove, Delete,
        "/v1/datasets/{dataset}/layers/{layer}", path_params = DatasetLayerPath,
        query = NoParameters, body = (), response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYER_VISIBILITY, LegacyDisplayLayerVisibility, Put,
        "/v1/datasets/{dataset}/layers/{layer}/visibility", path_params = DatasetLayerPath,
        query = NoParameters, body = LayerVisibility, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYER_ORDER, LegacyDisplayLayerOrder, Put,
        "/v1/datasets/{dataset}/layers/{layer}/order", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstanceOrderEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYER_TRANSFORM, LegacyDisplayLayerTransform, Put,
        "/v1/datasets/{dataset}/layers/{layer}/transform", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstanceTransformEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_LAYER_PLACEMENT, LegacyDisplayLayerPlacement, Put,
        "/v1/datasets/{dataset}/layers/{layer}/placement", path_params = DatasetLayerPath,
        query = NoParameters, body = ImageInstancePlacementEdit, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_route!(LEGACY_DISPLAY_COMPARISON_RESTORE, LegacyDisplayComparisonRestore, Post,
        "/v1/datasets/{dataset}/layers/restore", path_params = DatasetPath,
        query = NoParameters, body = newvolim_protocol::ViewerSnapshot, response = Vec<LayerChannelSummary>, access = AccessClass::View);
    declare_transport_route!(LegacyDisplayInstanceOverlays, Post,
        "/v1/datasets/{dataset}/instance-overlays", path_params = DatasetPath,
        query = NoParameters, body = Vec<ImageInstanceOverlays>, response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
    declare_transport_route!(LegacyObjectsMarkers3d, Get,
        "/v1/datasets/{dataset}/objects-3d", path_params = DatasetPath,
        query = newvolim_protocol::ObjectMarkersQuery, body = (), response = Vec<u8>,
        access = AccessClass::Read, request_content = WireContentType::Json,
        response_content = WireContentType::Binary("application/octet-stream"));
    declare_route!(LEGACY_ANNOTATIONS_PROJECTION, LegacyAnnotationsProjection, Get,
        "/v1/datasets/{dataset}/annotations/projection", path_params = DatasetPath,
        query = AnnotationSceneQuery, body = (), response = Vec<u32>, access = AccessClass::Read);
    declare_route!(
        LEGACY_LANDMARKS_SURFACE_PICK,
        LegacyLandmarksSurfacePick,
        Post,
        "/v1/datasets/{dataset}/landmarks/surface-pick",
        path_params = DatasetPath,
        query = NoParameters,
        body = newvolim_protocol::LandmarkSurfacePickRequest,
        response = newvolim_protocol::LandmarkSurfacePickResponse,
        access = AccessClass::Read
    );
    declare_route!(LEGACY_ANNOTATIONS_ROI_TABLES, LegacyAnnotationsRoiTables, Get,
        "/v1/datasets/{dataset}/annotations/roi-tables", path_params = DatasetPath,
        query = NoParameters, body = (), response = Vec<RoiTableSummary>, access = AccessClass::Read);
    declare_route!(
        LEGACY_ANNOTATIONS_SAVE,
        LegacyAnnotationsSave,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}/save",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = (),
        response = String,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_SAVE_TO,
        LegacyAnnotationsSaveTo,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}/save-to",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = AnnotationSaveTarget,
        response = AnnotationSaveReport,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_SAVE_ROI,
        LegacyAnnotationsSaveRoi,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}/save-roi",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = (),
        response = RoiSaveReport,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_RENEST,
        LegacyAnnotationsRenest,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}/renest",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Write
    );

    declare_route!(
        LEGACY_ANNOTATIONS_INSTANCE_SOURCES,
        LegacyAnnotationsInstanceSources,
        Get,
        "/v1/datasets/{dataset}/annotations/instances",
        path_params = DatasetPath,
        query = NoParameters,
        body = (),
        response = InstanceAnnotationSources,
        access = AccessClass::Read
    );
    declare_route!(LEGACY_ANNOTATIONS_INSTANCE_OWNERS, LegacyAnnotationsInstanceOwners, Get, "/v1/datasets/{dataset}/annotations/instance-owners", path_params = DatasetPath, query = InstanceAnnotationQuery, body = (), response = Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>, access = AccessClass::Read);
    declare_route!(
        LEGACY_PHYSICAL_OBJECTS_LIST,
        LegacyPhysicalObjectsList,
        Get,
        "/v1/datasets/{dataset}/physical-objects",
        path_params = DatasetPath,
        query = NoParameters,
        body = (),
        response = PhysicalObjectDocument,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_PHYSICAL_OBJECTS_IMPORT,
        LegacyPhysicalObjectsImport,
        Post,
        "/v1/datasets/{dataset}/physical-objects",
        path_params = DatasetPath,
        query = NoParameters,
        body = PhysicalObjectDocument,
        response = PhysicalObjectDocument,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_PHYSICAL_OBJECTS_CLEAR,
        LegacyPhysicalObjectsClear,
        Delete,
        "/v1/datasets/{dataset}/physical-objects",
        path_params = DatasetPath,
        query = NoParameters,
        body = (),
        response = PhysicalObjectDocument,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_PHYSICAL_OBJECTS_DISPLAY,
        LegacyPhysicalObjectsDisplay,
        Patch,
        "/v1/datasets/{dataset}/physical-objects/{id}",
        path_params = DatasetObjectIdPath,
        query = NoParameters,
        body = PhysicalObjectDisplayEdit,
        response = PhysicalObjectDocument,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_PHYSICAL_OBJECTS_DELETE,
        LegacyPhysicalObjectsDelete,
        Delete,
        "/v1/datasets/{dataset}/physical-objects/{id}",
        path_params = DatasetObjectIdPath,
        query = NoParameters,
        body = (),
        response = PhysicalObjectDocument,
        access = AccessClass::Write
    );
    declare_route!(LEGACY_ANNOTATIONS_LAYERS, LegacyAnnotationsLayers, Get, "/v1/datasets/{dataset}/annotations", path_params = DatasetPath, query = NoParameters, body = (), response = Vec<AnnotationLayerResponse>, access = AccessClass::Read);
    declare_route!(
        LEGACY_ANNOTATIONS_LAYER_CREATE,
        LegacyAnnotationsLayerCreate,
        Post,
        "/v1/datasets/{dataset}/annotations",
        path_params = DatasetPath,
        query = NoParameters,
        body = newvolim_protocol::AnnotationLayerCreateRequest,
        response = AnnotationLayerResponse,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_ROI_IMPORT,
        LegacyAnnotationsRoiImport,
        Post,
        "/v1/datasets/{dataset}/annotations/roi-tables/{name}",
        path_params = DatasetNamePath,
        query = NoParameters,
        body = (),
        response = AnnotationLayerResponse,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_LAYER,
        LegacyAnnotationsLayer,
        Get,
        "/v1/datasets/{dataset}/annotations/{layer}",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = (),
        response = AnnotationLayerResponse,
        access = AccessClass::Read
    );
    declare_route!(
        LEGACY_ANNOTATIONS_ADD,
        LegacyAnnotationsAdd,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = QuPathAnnotation,
        response = QuPathAnnotation,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_LAYER_DELETE,
        LegacyAnnotationsLayerDelete,
        Delete,
        "/v1/datasets/{dataset}/annotations/{layer}",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Write
    );
    declare_transport_route!(LegacyAnnotationsGeojsonExport, Get, "/v1/datasets/{dataset}/annotations/{layer}/geojson", path_params = DatasetLayerPath, query = NoParameters, body = (), response = Vec<u8>, access = AccessClass::Read, request_content = WireContentType::Json, response_content = WireContentType::Binary("application/geo+json"));
    declare_transport_route!(LegacyAnnotationsGeojsonImport, Put, "/v1/datasets/{dataset}/annotations/{layer}/geojson", path_params = DatasetLayerPath, query = NoParameters, body = Vec<u8>, response = AnnotationLayerResponse, access = AccessClass::Write, request_content = WireContentType::Binary("application/geo+json"), response_content = WireContentType::Json);
    declare_route!(LEGACY_ANNOTATIONS_STATE_REPLACE, LegacyAnnotationsStateReplace, Put, "/v1/datasets/{dataset}/annotations/{layer}/state", path_params = DatasetLayerPath, query = NoParameters, body = Vec<QuPathAnnotation>, response = AnnotationLayerResponse, access = AccessClass::Write);
    declare_route!(
        LEGACY_DISPLAY_ANNOTATION_VISIBILITY,
        LegacyDisplayAnnotationVisibility,
        Put,
        "/v1/datasets/{dataset}/annotations/{layer}/visibility",
        path_params = DatasetLayerPath,
        query = NoParameters,
        body = AnnotationVisibility,
        response = AnnotationLayerResponse,
        access = AccessClass::View
    );
    declare_route!(
        LEGACY_ANNOTATIONS_UPDATE,
        LegacyAnnotationsUpdate,
        Put,
        "/v1/datasets/{dataset}/annotations/{layer}/{id}",
        path_params = DatasetAnnotationPath,
        query = NoParameters,
        body = QuPathAnnotation,
        response = QuPathAnnotation,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_DELETE,
        LegacyAnnotationsDelete,
        Delete,
        "/v1/datasets/{dataset}/annotations/{layer}/{id}",
        path_params = DatasetAnnotationPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Write
    );
    declare_route!(
        LEGACY_ANNOTATIONS_DETACH,
        LegacyAnnotationsDetach,
        Post,
        "/v1/datasets/{dataset}/annotations/{layer}/{id}/detach",
        path_params = DatasetAnnotationPath,
        query = NoParameters,
        body = (),
        response = NoParameters,
        access = AccessClass::Write
    );

    /// Iterate every route contract from the declaration-generated canonical registry.
    pub fn inventory() -> impl Iterator<Item = &'static RouteInventoryEntry> {
        inventory::iter::<RouteInventoryEntry>.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_endpoint_contracts_are_stable() {
        assert_eq!(endpoints::SUBMIT_JOB.method, HttpMethod::Post);
        assert_eq!(endpoints::SUBMIT_JOB.path, "/v1/jobs");
        assert_eq!(endpoints::JOB_DETAIL.path, "/v1/jobs/{id}");
        assert_eq!(
            endpoints::COMPATIBLE_JOB_DEFINITIONS.path,
            "/v2/job-definitions/compatible"
        );
        assert_eq!(
            endpoints::CREATE_JOB_LAUNCH_DRAFT.path,
            "/v2/job-launch-drafts"
        );
        assert_eq!(endpoints::SUBMIT_JOB_BATCH.path, "/v2/job-batches");
        assert_eq!(
            <endpoints::SubmitJob as RouteContract>::OPERATION_ID,
            "SUBMIT_JOB"
        );
        fn assert_submit_contract<
            R: RouteContract<Body = JobSubmission, Response = JobSummary, Error = ApiProblem>,
        >() {
        }
        assert_submit_contract::<endpoints::SubmitJob>();
        fn assert_job_path<R: RouteContract<Path = endpoints::JobPath>>() {}
        assert_job_path::<endpoints::JobDetailRoute>();
    }

    #[test]
    fn tracking_contract_owns_path_query_and_policy() {
        let path = render_path::<endpoints::TrackingLineage>(&endpoints::DatasetTrackPath {
            dataset: "cells / one".into(),
            objects: "nuclei".into(),
            track: 41,
        })
        .unwrap();
        assert_eq!(
            path,
            "/v1/datasets/cells%20%2F%20one/tracking/nuclei/lineage/41"
        );
        assert_eq!(
            <endpoints::TrackingLineage as RouteContract>::ACCESS,
            AccessClass::Read
        );
        assert!(endpoints::inventory().any(|route| {
            route.operation_id == "TRACKING_LINEAGE"
                && route.path == endpoints::TRACKING_LINEAGE.path
        }));
    }

    #[test]
    fn api_problem_keeps_machine_code_separate_from_text() {
        let problem = ApiProblem::new("staleRevision", "the dataset changed");
        let wire = serde_json::to_value(problem).unwrap();
        assert_eq!(wire["code"], "staleRevision");
        assert_eq!(wire["message"], "the dataset changed");
    }

    #[test]
    fn route_contract_renders_browser_path_and_inventory_from_one_template() {
        let path = render_path::<endpoints::JobDetailRoute>(&endpoints::JobPath {
            id: "job / 7".into(),
        })
        .unwrap();
        assert_eq!(path, "/v1/jobs/job%20%2F%207");
        let detail = endpoints::inventory()
            .find(|entry| entry.operation_id == "JOB_DETAIL")
            .unwrap();
        assert_eq!(
            detail.path,
            <endpoints::JobDetailRoute as RouteContract>::PATH
        );
        assert_eq!(detail.method.as_str(), "GET");
        assert_eq!(detail.access, AccessClass::Read);
        let export = endpoints::inventory()
            .find(|entry| entry.operation_id == "OBJECT_EXPORT")
            .unwrap();
        assert_eq!(
            export.response_content,
            WireContentType::Binary("text/csv; charset=utf-8")
        );
    }

    #[test]
    fn every_compatibility_route_names_its_owner_and_removal_condition() {
        let compatibility = endpoints::inventory()
            .filter_map(|route| route.compatibility)
            .collect::<Vec<_>>();
        assert!(!compatibility.is_empty());
        for policy in compatibility {
            assert!(!policy.owner.is_empty());
            assert!(!policy.removal_condition.is_empty());
            assert_eq!(policy.codec_version, 1);
        }
        assert_eq!(<endpoints::SubmitJob as RouteContract>::COMPATIBILITY, None);
    }
}
