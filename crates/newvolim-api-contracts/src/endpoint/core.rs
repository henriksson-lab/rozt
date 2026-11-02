use std::marker::PhantomData;

use newvolim_protocol::AccessClass;
use serde::{Deserialize, Serialize};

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
    type HandlerPath;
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

pub trait TypedJsonRouteContract: RouteContract {}
pub trait GetRouteContract: RouteContract {}
pub trait PostRouteContract: RouteContract {}
pub trait PutRouteContract: RouteContract {}
pub trait PatchRouteContract: RouteContract {}
pub trait DeleteRouteContract: RouteContract {}

/// Upgrade routes whose HTTP response is the WebSocket handshake while their associated message
/// types describe the frames exchanged after the upgrade.
pub trait WebSocketRouteContract: RouteContract {
    type ClientTextMessage;
    type ClientBinaryMessage;
    type ServerTextMessage;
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
