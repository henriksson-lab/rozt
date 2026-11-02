//! Typed HTTP endpoint descriptors shared by server and Rust clients.
//!
//! These descriptors do not prescribe a web framework. They bind method, path template, request
//! and response types, allowing route adapters and clients to migrate incrementally without a
//! second set of wire structs.

use std::marker::PhantomData;

use serde::{Deserialize, Serialize};

use newvolim_protocol::AccessClass;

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

/// Marker for operations whose complete public JSON DTO contract lives in this crate. Historical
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
                owner: concat!("newvolim-server::", stringify!($marker)),
                removal_condition: concat!(
                    "remove ",
                    stringify!($marker),
                    " compatibility after its server handler accepts ",
                    stringify!($path_params),
                    " directly instead of ",
                    stringify!($handler_path),
                    " and its route parity test no longer exercises HandlerPath"
                ),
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
                owner: concat!("newvolim-server::", stringify!($marker)),
                removal_condition: concat!(
                    "remove ",
                    stringify!($marker),
                    " compatibility after its server handler accepts ",
                    stringify!($path_params),
                    " directly instead of ",
                    stringify!($handler_path),
                    " and its route parity test no longer exercises HandlerPath"
                ),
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

pub mod endpoints;

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{ApiProblem, JobSubmission, JobSummary};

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
            .filter_map(|route| route.compatibility.map(|policy| (route, policy)))
            .collect::<Vec<_>>();
        assert!(!compatibility.is_empty());
        for (route, policy) in compatibility {
            assert!(policy.owner.starts_with("newvolim-server::"));
            assert!(policy.owner.ends_with(route.marker));
            assert!(policy.removal_condition.contains(route.marker));
            assert!(policy.removal_condition.contains("server handler accepts"));
            assert!(policy.removal_condition.contains("route parity test"));
            assert_eq!(policy.codec_version, 1);
        }
        assert_eq!(<endpoints::SubmitJob as RouteContract>::COMPATIBILITY, None);
    }

    #[test]
    fn live_endpoint_markers_are_domain_names_not_migration_status() {
        for route in endpoints::inventory() {
            assert!(
                !route.marker.starts_with("Legacy"),
                "live route {} still exposes migration marker {}",
                route.path,
                route.marker
            );
        }
        let source = include_str!("endpoint/endpoints.rs");
        assert!(!source.contains("Legacy"));
        assert!(!source.contains("LEGACY_"));
    }

    #[test]
    fn render_inventory_contains_only_the_current_browser_transports() {
        let paths = endpoints::inventory()
            .map(|route| route.path)
            .collect::<std::collections::BTreeSet<_>>();
        for current in [
            "/v1/datasets/{dataset}/portable/plan",
            "/v1/datasets/{dataset}/portable/chunks",
            "/v1/datasets/{dataset}/portable/source-plan",
            "/v1/datasets/{dataset}/portable/source-chunks",
            "/v1/datasets/{dataset}/labels/{label}/raw/{plane}/{level}/{cut}/{tileU}/{tileV}",
        ] {
            assert!(
                paths.contains(current),
                "missing current browser route {current}"
            );
        }
        for retired in [
            "/v1/datasets/{dataset}/tiles/xy/{level}/{tileX}/{tileY}",
            "/v1/datasets/{dataset}/tiles/{plane}/{level}/{cut}/{tileU}/{tileV}",
            "/v1/datasets/{dataset}/portable/rays",
            "/v1/datasets/{dataset}/portable/scene",
        ] {
            assert!(
                !paths.contains(retired),
                "retired render route returned: {retired}"
            );
        }
    }
}
