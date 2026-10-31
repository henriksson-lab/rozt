//! Typed HTTP endpoint descriptors shared by server and Rust clients.
//!
//! These descriptors do not prescribe a web framework. They bind method, path template, request
//! and response types, allowing route adapters and clients to migrate incrementally without a
//! second set of wire structs.

use std::marker::PhantomData;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AccessClass, AuthSession, BandResponse, BinaryVolumeFrame, CatalogCreateDirectoryRequest,
    CatalogDirectoryList, CatalogMoveDatasetsRequest, CompatibleJobDefinitions,
    CompatibleJobDefinitionsRequest, CreateJobLaunchDraftRequest, DatasetList, DatasetVersion,
    ExportRequest, FeatureSeries, FrameRequest, GateEvaluateRequest, GateEvaluateResponse,
    GatePlotRequest, GatePlotResponse, GateReviewMutation, HealthResponse, JobBatchSubmission,
    JobBatchSubmissionResult, JobDefinitionSummary, JobDetail, JobLaunchDraft, JobProjectionEvent,
    JobSubmission, JobSummary, LineageAnnotationMutation, LineageAnnotationSnapshot,
    LineageComponent, LineageResponse, LoginRequest, OperationPolicy, PlateDetail, PlateListEntry,
    ResolvedTrackingObject, ReviewSummary, SceneSettings, SegmentDetachRequest, SegmentInfo,
    SegmentMapEditResponse, SegmentMapStatus, SegmentMergeRequest, SegmentSplitRequest,
    SegmentSplitResponse, SegmentUndoRequest, TrackDetail, TrackSeries, TrackingBandQuery,
    TrackingEditRequest, TrackingEditResponse, TrackingLineageQuery, TrackingOverviewQuery,
    TrackingSeriesBatchRequest, TrackingSeriesQuery, TrackingTrailsQuery, TrailsResponse,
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

/// Empty path/query/body contract.  Using this instead of `()` keeps generated schemas and
/// service traits explicit while still serializing to an empty object when a transport needs it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoParameters {}

/// Explicit transport boundary for legacy handlers whose request bytes are decoded by a
/// private/external codec rather than the shared JSON protocol.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OpaqueRequestBody(pub Vec<u8>);

/// Explicit transport boundary for legacy handlers whose response bytes are not a public shared
/// DTO. This is intentionally not `serde_json::Value`: consumers must not infer a JSON contract.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OpaqueResponseBody(pub Vec<u8>);

/// Query fields interpreted by a legacy handler rather than a shared protocol DTO.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OpaqueQueryParameters;

/// Path fields for compact legacy contracts. New public contracts should use named DTOs; this
/// map exists so migrated browser builders still render through the canonical route template.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct OpaquePathParameters(pub std::collections::BTreeMap<String, String>);

/// Stable machine-readable failure returned by typed JSON endpoints.  Human text is deliberately
/// separate from `code`: clients branch on the code and may display the message.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiProblem {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<u64>,
}

impl ApiProblem {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
            current_revision: None,
        }
    }
}

/// Complete compile-time contract for one HTTP operation. Framework and browser adapters consume
/// this trait, so path/query/body/response/error types cannot be declared independently.
pub trait RouteContract: 'static {
    type Path: Serialize + for<'de> Deserialize<'de>;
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
}

pub const fn route_inventory_entry<R: RouteContract>() -> RouteInventoryEntry {
    RouteInventoryEntry {
        method: R::METHOD,
        path: R::PATH,
        operation_id: R::OPERATION_ID,
        marker: R::MARKER,
        access: R::ACCESS,
        request_content: R::REQUEST_CONTENT,
        response_content: R::RESPONSE_CONTENT,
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

        pub const $constant: Endpoint<$body, $response> = Endpoint::new(HttpMethod::$method, $path);
    };
}

/// Compact contracts for the pre-existing API surface. They make route authority mechanical
/// while keeping unknown/private payloads explicitly opaque until a shared DTO is introduced.
macro_rules! declare_opaque_routes {
    ($( $marker:ident, $method:ident, $path:literal, $access:expr; )+) => {
        $(
            #[derive(Clone, Copy, Debug, Default)]
            pub struct $marker;

            impl RouteContract for $marker {
                type Path = OpaquePathParameters;
                type Query = OpaqueQueryParameters;
                type Body = OpaqueRequestBody;
                type Response = OpaqueResponseBody;
                type Error = ApiProblem;

                const METHOD: HttpMethod = HttpMethod::$method;
                const PATH: &'static str = $path;
                const OPERATION_ID: &'static str = stringify!($marker);
                const MARKER: &'static str = stringify!($marker);
                const ACCESS: AccessClass = $access;
            }
        )+

        pub const OPAQUE_INVENTORY: &[RouteInventoryEntry] = &[
            $(route_inventory_entry::<$marker>(),)+
        ];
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
    pub struct JobPath {
        pub id: String,
    }

    #[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct DatasetPath {
        pub dataset: String,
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
    pub const OBJECT_EXPORT: Endpoint<ExportRequest, Vec<u8>> =
        Endpoint::new(HttpMethod::Post, ObjectExport::PATH);

    #[derive(Clone, Copy, Debug, Default)]
    pub struct RenderFrame;
    impl RouteContract for RenderFrame {
        type Path = NoParameters;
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
    pub const RENDER_FRAME: Endpoint<FrameRequest, Vec<u8>> =
        Endpoint::new(HttpMethod::Post, RenderFrame::PATH);

    #[derive(Clone, Copy, Debug, Default)]
    pub struct FrameSocket;
    impl RouteContract for FrameSocket {
        type Path = NoParameters;
        type Query = NoParameters;
        type Body = FrameRequest;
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
    pub const FRAME_SOCKET: Endpoint<FrameRequest, BinaryVolumeFrame> =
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

    declare_opaque_routes! {
        LegacyVesselTracingPreview, Post, "/v1/datasets/{dataset}/vessel-tracing/preview", AccessClass::Read;
        LegacyDisplayLayerPlacement, Put, "/v1/datasets/{dataset}/layers/{layer}/placement", AccessClass::View;
        LegacyDisplayComparisonRestore, Post, "/v1/datasets/{dataset}/layers/restore", AccessClass::View;
        LegacyDisplayInstanceOverlays, Post, "/v1/datasets/{dataset}/instance-overlays", AccessClass::Read;
        LegacyAnnotationsInstanceSources, Get, "/v1/datasets/{dataset}/annotations/instances", AccessClass::Read;
        LegacyAnnotationsInstanceOwners, Get, "/v1/datasets/{dataset}/annotations/instance-owners", AccessClass::Read;
        LegacyModelsList, Get, "/v1/models", AccessClass::Read;
        LegacyModelsAliasSet, Post, "/v1/model-aliases", AccessClass::Write;
        LegacyModelsArchiveSet, Post, "/v1/models/{model_id}/revisions/{revision_id}/archive", AccessClass::Write;
        LegacyModelsPreviewArtifact, Get, "/v1/models/{model_id}/revisions/{revision_id}/artifacts/{role}", AccessClass::Read;
        LegacyAnnotationSnapshotsGet, Get, "/v1/annotation-snapshots/{id}", AccessClass::Read;
        LegacyDatasetsScanStatus, Get, "/v1/datasets/rescan", AccessClass::Read;
        LegacyDatasetsRescan, Post, "/v1/datasets/rescan", AccessClass::Write;
        LegacyDatasetsMetadataRefresh, Post, "/v1/datasets/metadata/refresh", AccessClass::Read;
        LegacyDatasetsMetadataPatch, Patch, "/v1/datasets/metadata", AccessClass::Write;
        LegacyCollectionsList, Get, "/v1/collections", AccessClass::Read;
        LegacyCollectionsRescan, Post, "/v1/collections/rescan", AccessClass::Write;
        LegacyCollectionsGet, Get, "/v1/collections/{id}", AccessClass::Read;
        LegacyCollectionsRefreshMetadata, Post, "/v1/collections/{id}/refresh-metadata", AccessClass::Write;
        LegacyCollectionsEmbedding, Get, "/v1/collections/{id}/embeddings/{embedding_id}", AccessClass::Read;
        LegacyCollectionsQueryEmbedding, Post, "/v1/collections/{id}/query/embedding", AccessClass::Read;
        LegacyCollectionsQueryHistogram, Post, "/v1/collections/{id}/query/histogram", AccessClass::Read;
        LegacyCollectionsLookupObjects, Post, "/v1/collections/{id}/query/objects", AccessClass::Read;
        LegacyCollectionsObjectCrop, Get, "/v1/collections/{id}/object-crop", AccessClass::Read;
        LegacyDatasetsThumbnail, Get, "/v1/datasets/{dataset}/thumbnail", AccessClass::Read;
        LegacyDatasetImageDescriptor, Get, "/v1/datasets/{dataset}/image", AccessClass::Read;
        LegacyDatasetImageGroup, Get, "/v1/datasets/{dataset}/image-group", AccessClass::Read;
        LegacyDatasetMetadataGet, Get, "/v1/datasets/{dataset}/metadata", AccessClass::Read;
        LegacyDatasetMetadataReplace, Put, "/v1/datasets/{dataset}/metadata", AccessClass::Write;
        LegacyJobsDefinitionsV2, Get, "/v2/job-definitions", AccessClass::Read;
        LegacyJobsCompatibility, Post, "/v2/job-definitions/compatibility", AccessClass::Read;
        LegacyJobsDraftsGet, Get, "/v2/job-launch-drafts/{id}", AccessClass::Read;
        LegacyJobsDraftsPatch, Patch, "/v2/job-launch-drafts/{id}", AccessClass::Jobs;
        LegacyJobsDraftsDelete, Delete, "/v2/job-launch-drafts/{id}", AccessClass::Jobs;
        LegacyJobsBatchGet, Get, "/v2/job-batches/{id}", AccessClass::Read;
        LegacyJobsBatchCancel, Post, "/v2/job-batches/{id}/cancel", AccessClass::Jobs;
        LegacyJobsOutputRoots, Get, "/v1/job-output-roots", AccessClass::Read;
        LegacyUploadsCreate, Post, "/v1/uploads", AccessClass::Jobs;
        LegacyUploadsStatus, Get, "/v1/uploads/{id}", AccessClass::Read;
        LegacyUploadsDelete, Delete, "/v1/uploads/{id}", AccessClass::Jobs;
        LegacyUploadsComplete, Post, "/v1/uploads/{id}/complete", AccessClass::Jobs;
        LegacyUploadsAppend, Put, "/v1/uploads/{id}/files/{index}", AccessClass::Jobs;
        LegacyJobsProjections, Get, "/v2/jobs/projections", AccessClass::Read;
        LegacyJobsNotifications, Get, "/v1/jobs/notifications", AccessClass::Read;
        LegacyJobsClearCompleted, Delete, "/v1/jobs/completed", AccessClass::Jobs;
        LegacyJobsClear, Delete, "/v1/jobs/{id}", AccessClass::Jobs;
        LegacyJobsProgress, Get, "/v1/jobs/{id}/progress", AccessClass::Read;
        LegacyJobsEvents, Get, "/v1/jobs/{id}/events", AccessClass::Read;
        LegacyJobsStdout, Get, "/v1/jobs/{id}/stdout", AccessClass::Read;
        LegacyJobsStderr, Get, "/v1/jobs/{id}/stderr", AccessClass::Read;
        LegacyJobsArtifact, Get, "/v1/jobs/{id}/artifacts/{name}", AccessClass::Read;
        LegacyJobsCancel, Post, "/v1/jobs/{id}/cancel", AccessClass::Jobs;
        LegacyJobsPause, Post, "/v1/jobs/{id}/pause", AccessClass::Jobs;
        LegacyJobsResume, Post, "/v1/jobs/{id}/resume", AccessClass::Jobs;
        LegacyJobsApprove, Post, "/v1/jobs/{id}/approve", AccessClass::Jobs;
        LegacyJobsReject, Post, "/v1/jobs/{id}/reject", AccessClass::Jobs;
        LegacyJobsPreview, Get, "/v1/jobs/{id}/preview", AccessClass::Read;
        LegacyJobsPreviewTile, Get, "/v1/jobs/{id}/preview/tiles/xy/{level}/{tile_x}/{tile_y}", AccessClass::Read;
        LegacyJobsPreviewPlaneTile, Get, "/v1/jobs/{id}/preview/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}", AccessClass::Read;
        LegacyAnnotationSnapshotsList, Get, "/v1/datasets/{dataset}/annotation-snapshots", AccessClass::Read;
        LegacyJobsRetryCleanup, Post, "/v1/jobs/{id}/retry-cleanup", AccessClass::Jobs;
        LegacyJobsRetry, Post, "/v1/jobs/{id}/retry", AccessClass::Jobs;
        LegacyDatasetZarr, Get, "/v1/datasets/{dataset}/zarr/{*asset}", AccessClass::Read;
        LegacyDatasetTile, Get, "/v1/datasets/{dataset}/tiles/xy/{level}/{tile_x}/{tile_y}", AccessClass::Read;
        LegacyDatasetPlaneTile, Get, "/v1/datasets/{dataset}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}", AccessClass::Read;
        LegacyDatasetFeatures, Get, "/v1/datasets/{dataset}/features", AccessClass::Read;
        LegacyAnnotationSnapshotsCreate, Post, "/v1/datasets/{dataset}/annotation-snapshots", AccessClass::Write;
        LegacyMoviesList, Get, "/v1/datasets/{dataset}/movies", AccessClass::Read;
        LegacyMoviesCreate, Post, "/v1/datasets/{dataset}/movies", AccessClass::Write;
        LegacyMoviesGet, Get, "/v1/datasets/{dataset}/movies/{id}", AccessClass::Read;
        LegacyMoviesThumbnail, Get, "/v1/datasets/{dataset}/movies/{id}/keyframes/{keyframe}/thumbnail", AccessClass::Read;
        LegacyMoviesUpdate, Put, "/v1/datasets/{dataset}/movies/{id}", AccessClass::Write;
        LegacyMoviesDelete, Delete, "/v1/datasets/{dataset}/movies/{id}", AccessClass::Write;
        LegacyBookmarksList, Get, "/v1/datasets/{dataset}/bookmarks", AccessClass::Read;
        LegacyBookmarksCreate, Post, "/v1/datasets/{dataset}/bookmarks", AccessClass::View;
        LegacyBookmarksGet, Get, "/v1/datasets/{dataset}/bookmarks/{id}", AccessClass::Read;
        LegacyBookmarksUpdate, Put, "/v1/datasets/{dataset}/bookmarks/{id}", AccessClass::View;
        LegacyBookmarksDelete, Delete, "/v1/datasets/{dataset}/bookmarks/{id}", AccessClass::View;
        LegacyBookmarksShare, Post, "/v1/datasets/{dataset}/bookmarks/{id}/shares", AccessClass::View;
        LegacySharedViewsCreate, Post, "/v1/datasets/{dataset}/shared-views", AccessClass::View;
        LegacySharedViewsList, Get, "/v1/datasets/{dataset}/shared-views", AccessClass::Read;
        LegacySharedViewsGet, Get, "/v1/shared-views/{token}", AccessClass::Read;
        LegacySharedViewsRevoke, Delete, "/v1/shared-views/{token}", AccessClass::View;
        LegacyLabelsPaint, Post, "/v1/datasets/{dataset}/labels/{label}/paint", AccessClass::Write;
        LegacyDatasetRegions, Get, "/v1/datasets/{dataset}/regions", AccessClass::Read;
        LegacyDatasetPlaneProfile, Get, "/v1/datasets/{dataset}/profile/{plane}", AccessClass::Read;
        LegacySamPreview, Post, "/v1/datasets/{dataset}/sam/preview", AccessClass::Write;
        LegacySamWorkAreaList, Get, "/v1/datasets/{dataset}/sam/work-areas", AccessClass::Read;
        LegacySamWorkAreaCreate, Post, "/v1/datasets/{dataset}/sam/work-areas", AccessClass::Write;
        LegacySamWorkAreaRead, Get, "/v1/datasets/{dataset}/sam/work-areas/{id}", AccessClass::Read;
        LegacySamWorkAreaEdit, Patch, "/v1/datasets/{dataset}/sam/work-areas/{id}", AccessClass::Write;
        LegacySamWorkAreaDelete, Delete, "/v1/datasets/{dataset}/sam/work-areas/{id}", AccessClass::Write;
        LegacySamWorkAreaPreview, Get, "/v1/datasets/{dataset}/sam/work-areas/{id}/preview", AccessClass::Read;
        LegacySamWorkAreaClear, Delete, "/v1/datasets/{dataset}/sam/work-areas/{id}/prompts", AccessClass::Write;
        LegacySamMaskSessionCreate, Post, "/v1/datasets/{dataset}/sam/mask-sessions", AccessClass::Write;
        LegacySamMaskSessionEdit, Patch, "/v1/datasets/{dataset}/sam/mask-sessions/{id}", AccessClass::Write;
        LegacySamMaskSessionDelete, Delete, "/v1/datasets/{dataset}/sam/mask-sessions/{id}", AccessClass::Write;
        LegacySamAccept, Post, "/v1/datasets/{dataset}/sam/accept", AccessClass::Write;
        LegacySamPropagationStart, Post, "/v1/datasets/{dataset}/sam/propagations", AccessClass::Write;
        LegacySamPropagationStatus, Get, "/v1/datasets/{dataset}/sam/propagations/{id}", AccessClass::Read;
        LegacySamPropagationCancel, Delete, "/v1/datasets/{dataset}/sam/propagations/{id}", AccessClass::Write;
        LegacySamPropagationSlice, Get, "/v1/datasets/{dataset}/sam/propagations/{id}/slices/{z}", AccessClass::Read;
        LegacySamPropagationCorrect, Post, "/v1/datasets/{dataset}/sam/propagations/{id}/correct", AccessClass::Write;
        LegacySamPropagationCommit, Post, "/v1/datasets/{dataset}/sam/propagations/{id}/commit", AccessClass::Write;
        LegacyLabelsTile, Get, "/v1/datasets/{dataset}/labels/{label}/tiles/xy/{level}/{tile_x}/{tile_y}", AccessClass::Read;
        LegacyLabelsPlaneTile, Get, "/v1/datasets/{dataset}/labels/{label}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}", AccessClass::Read;
        LegacyLabelsRawPlaneTile, Get, "/v1/datasets/{dataset}/labels/{label}/raw/{plane}/{level}/{cut}/{tile_u}/{tile_v}", AccessClass::Read;
        LegacyLabelsValue, Get, "/v1/datasets/{dataset}/labels/{label}/value", AccessClass::Read;
        LegacyLabelsReview, Get, "/v1/datasets/{dataset}/labels/{label}/review", AccessClass::Read;
        LegacyLabelsReviewEdit, Patch, "/v1/datasets/{dataset}/labels/{label}/review", AccessClass::Write;
        LegacyLabelsReviewItem, Get, "/v1/datasets/{dataset}/labels/{label}/review/{id}", AccessClass::Read;
        LegacyObjectsQuery, Get, "/v1/datasets/{dataset}/objects/{objects}", AccessClass::Read;
        LegacyObjectsRow, Get, "/v1/datasets/{dataset}/objects/{objects}/rows/{row}", AccessClass::Read;
        LegacyObjectsItem, Get, "/v1/datasets/{dataset}/objects/{objects}/items/{id}", AccessClass::Read;
        LegacyObjectsReview, Get, "/v1/datasets/{dataset}/objects/{objects}/review", AccessClass::Read;
        LegacyObjectsReviewEdit, Patch, "/v1/datasets/{dataset}/objects/{objects}/review", AccessClass::Write;
        LegacyObjectsMarkers3d, Get, "/v1/datasets/{dataset}/objects-3d", AccessClass::Read;
        LegacySegmentationsTrash, Delete, "/v1/datasets/{dataset}/segmentations/{name}", AccessClass::Write;
        LegacySegmentationsTrashList, Get, "/v1/datasets/{dataset}/segmentations/trash", AccessClass::Read;
        LegacySegmentationsRestore, Post, "/v1/datasets/{dataset}/segmentations/trash/{id}/restore", AccessClass::Write;
        LegacyDisplayChannels, Get, "/v1/datasets/{dataset}/channels", AccessClass::Read;
        LegacyDisplayChannelEdit, Post, "/v1/datasets/{dataset}/channels", AccessClass::View;
        LegacyDisplayLayerAdd, Post, "/v1/datasets/{dataset}/layers", AccessClass::View;
        LegacyDisplayLayersState, Put, "/v1/datasets/{dataset}/layers/state", AccessClass::View;
        LegacyDisplayLayerRemove, Delete, "/v1/datasets/{dataset}/layers/{layer}", AccessClass::View;
        LegacyDisplayLayerVisibility, Put, "/v1/datasets/{dataset}/layers/{layer}/visibility", AccessClass::View;
        LegacyDisplayLayerOrder, Put, "/v1/datasets/{dataset}/layers/{layer}/order", AccessClass::View;
        LegacyDisplayLayerTransform, Put, "/v1/datasets/{dataset}/layers/{layer}/transform", AccessClass::View;
        LegacyPhysicalObjectsList, Get, "/v1/datasets/{dataset}/physical-objects", AccessClass::Read;
        LegacyPhysicalObjectsImport, Post, "/v1/datasets/{dataset}/physical-objects", AccessClass::Write;
        LegacyPhysicalObjectsClear, Delete, "/v1/datasets/{dataset}/physical-objects", AccessClass::Write;
        LegacyPhysicalObjectsDisplay, Patch, "/v1/datasets/{dataset}/physical-objects/{id}", AccessClass::Write;
        LegacyPhysicalObjectsDelete, Delete, "/v1/datasets/{dataset}/physical-objects/{id}", AccessClass::Write;
        LegacyAnnotationsLayers, Get, "/v1/datasets/{dataset}/annotations", AccessClass::Read;
        LegacyAnnotationsLayerCreate, Post, "/v1/datasets/{dataset}/annotations", AccessClass::Write;
        LegacyAnnotationsProjection, Get, "/v1/datasets/{dataset}/annotations/projection", AccessClass::Read;
        LegacyLandmarksSurfacePick, Post, "/v1/datasets/{dataset}/landmarks/surface-pick", AccessClass::Read;
        LegacyAnnotationsRoiTables, Get, "/v1/datasets/{dataset}/annotations/roi-tables", AccessClass::Read;
        LegacyAnnotationsRoiImport, Post, "/v1/datasets/{dataset}/annotations/roi-tables/{name}", AccessClass::Write;
        LegacyAnnotationsLayer, Get, "/v1/datasets/{dataset}/annotations/{layer}", AccessClass::Read;
        LegacyAnnotationsAdd, Post, "/v1/datasets/{dataset}/annotations/{layer}", AccessClass::Write;
        LegacyAnnotationsLayerDelete, Delete, "/v1/datasets/{dataset}/annotations/{layer}", AccessClass::Write;
        LegacyAnnotationsGeojsonExport, Get, "/v1/datasets/{dataset}/annotations/{layer}/geojson", AccessClass::Read;
        LegacyAnnotationsGeojsonImport, Put, "/v1/datasets/{dataset}/annotations/{layer}/geojson", AccessClass::Write;
        LegacyAnnotationsStateReplace, Put, "/v1/datasets/{dataset}/annotations/{layer}/state", AccessClass::Write;
        LegacyDisplayAnnotationVisibility, Put, "/v1/datasets/{dataset}/annotations/{layer}/visibility", AccessClass::View;
        LegacyAnnotationsSave, Post, "/v1/datasets/{dataset}/annotations/{layer}/save", AccessClass::Write;
        LegacyAnnotationsSaveTo, Post, "/v1/datasets/{dataset}/annotations/{layer}/save-to", AccessClass::Write;
        LegacyAnnotationsSaveRoi, Post, "/v1/datasets/{dataset}/annotations/{layer}/save-roi", AccessClass::Write;
        LegacyAnnotationsRenest, Post, "/v1/datasets/{dataset}/annotations/{layer}/renest", AccessClass::Write;
        LegacyAnnotationsUpdate, Put, "/v1/datasets/{dataset}/annotations/{layer}/{id}", AccessClass::Write;
        LegacyAnnotationsDelete, Delete, "/v1/datasets/{dataset}/annotations/{layer}/{id}", AccessClass::Write;
        LegacyAnnotationsDetach, Post, "/v1/datasets/{dataset}/annotations/{layer}/{id}/detach", AccessClass::Write;
        LegacyPortableScene, Get, "/v1/datasets/{dataset}/portable/scene", AccessClass::Read;
        LegacyPortablePlan, Get, "/v1/datasets/{dataset}/portable/plan", AccessClass::Read;
        LegacyPortableSourcePlan, Get, "/v1/datasets/{dataset}/portable/source-plan", AccessClass::Read;
        LegacyPortableRays, Get, "/v1/datasets/{dataset}/portable/rays", AccessClass::Read;
        LegacyPortableChunks, Post, "/v1/datasets/{dataset}/portable/chunks", AccessClass::Read;
        LegacyPortableSourceChunks, Post, "/v1/datasets/{dataset}/portable/source-chunks", AccessClass::Read;
    }

    /// Iterate every typed and compact legacy route contract from one canonical registry.
    pub fn inventory() -> impl Iterator<Item = &'static RouteInventoryEntry> {
        TYPED_INVENTORY.iter().chain(OPAQUE_INVENTORY)
    }
    pub const TYPED_INVENTORY: &[RouteInventoryEntry] = &[
        route_inventory_entry::<Health>(),
        route_inventory_entry::<AuthSessionRoute>(),
        route_inventory_entry::<AuthLogin>(),
        route_inventory_entry::<AuthGuest>(),
        route_inventory_entry::<AuthLogout>(),
        route_inventory_entry::<AuthPolicy>(),
        route_inventory_entry::<ListDatasets>(),
        route_inventory_entry::<CatalogDirectories>(),
        route_inventory_entry::<CatalogCreateDirectory>(),
        route_inventory_entry::<CatalogMove>(),
        route_inventory_entry::<ListJobs>(),
        route_inventory_entry::<JobProjection>(),
        route_inventory_entry::<SubmitJob>(),
        route_inventory_entry::<JobDetailRoute>(),
        route_inventory_entry::<JobDefinitions>(),
        route_inventory_entry::<CompatibleJobDefinitionsRoute>(),
        route_inventory_entry::<CreateJobLaunchDraft>(),
        route_inventory_entry::<SubmitJobBatch>(),
        route_inventory_entry::<InvalidateDataset>(),
        route_inventory_entry::<ListPlates>(),
        route_inventory_entry::<GetPlate>(),
        route_inventory_entry::<ObjectGatePlot>(),
        route_inventory_entry::<ObjectGateEvaluate>(),
        route_inventory_entry::<ObjectReviewFromGate>(),
        route_inventory_entry::<ObjectExport>(),
        route_inventory_entry::<RenderFrame>(),
        route_inventory_entry::<FrameSocket>(),
        route_inventory_entry::<GetSceneSettings>(),
        route_inventory_entry::<SetSceneSettings>(),
        route_inventory_entry::<SegmentMapStatusRoute>(),
        route_inventory_entry::<SegmentMapMerge>(),
        route_inventory_entry::<SegmentMapUndo>(),
        route_inventory_entry::<SegmentMapRedo>(),
        route_inventory_entry::<SegmentMapSplit>(),
        route_inventory_entry::<SegmentMapDetach>(),
        route_inventory_entry::<SegmentInfoRoute>(),
        route_inventory_entry::<TrackingTrack>(),
        route_inventory_entry::<TrackingLineage>(),
        route_inventory_entry::<TrackingOverview>(),
        route_inventory_entry::<TrackingAnnotations>(),
        route_inventory_entry::<TrackingAnnotationsMutate>(),
        route_inventory_entry::<TrackingResolve>(),
        route_inventory_entry::<TrackingTrails>(),
        route_inventory_entry::<TrackingSeries>(),
        route_inventory_entry::<TrackingSeriesBatch>(),
        route_inventory_entry::<TrackingBand>(),
        route_inventory_entry::<TrackingEdits>(),
    ];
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
}
