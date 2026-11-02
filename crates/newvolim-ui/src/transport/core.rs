use newvolim_api_contracts::endpoints;
use serde::{de::DeserializeOwned, Serialize};
use std::{fmt, marker::PhantomData};

/// Percent-encode one path segment without allowing it to introduce route separators.
pub(super) fn encode_path(segment: &str) -> String {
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

/// A URL whose path and query were constructed from one shared route contract.
///
/// Keeping the marker in the type lets the HTTP adapter bind the request body and
/// decoded response to the same declaration; a plain `String` is deliberately not
/// accepted by the typed adapter.
pub(crate) struct RouteTarget<R: newvolim_api_contracts::RouteContract> {
    url: String,
    _route: PhantomData<fn() -> R>,
}

impl<R: newvolim_api_contracts::RouteContract> Clone for RouteTarget<R> {
    fn clone(&self) -> Self {
        Self {
            url: self.url.clone(),
            _route: PhantomData,
        }
    }
}

impl<R: newvolim_api_contracts::RouteContract> fmt::Display for RouteTarget<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.url.fmt(formatter)
    }
}

impl<R: newvolim_api_contracts::RouteContract> RouteTarget<R> {
    pub(crate) fn as_str(&self) -> &str {
        &self.url
    }
}

/// Build a URL from the exact path and query DTOs declared by `R`.
pub(crate) fn route_target<R>(
    origin: &str,
    path: &R::Path,
    query: &R::Query,
) -> Result<RouteTarget<R>, String>
where
    R: newvolim_api_contracts::RouteContract,
    R::Query: Serialize,
{
    let path = newvolim_api_contracts::render_path::<R>(path)?;
    let query = serde_urlencoded::to_string(query).map_err(|error| error.to_string())?;
    let mut url = format!("{}{path}", origin.trim_end_matches('/'));
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query);
    }
    Ok(RouteTarget {
        url,
        _route: PhantomData,
    })
}

pub(crate) fn websocket_target<R>(
    origin: &str,
    path: &R::Path,
    query: &R::Query,
) -> Result<RouteTarget<R>, String>
where
    R: newvolim_api_contracts::WebSocketRouteContract,
    R::Query: Serialize,
{
    let mut target = route_target::<R>(origin, path, query)?;
    target.url = if let Some(rest) = target.url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = target.url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return Err("WebSocket route requires an HTTP(S) origin".into());
    };
    Ok(target)
}

pub(crate) fn decode_websocket_text<R>(text: &str) -> Result<R::ServerTextMessage, String>
where
    R: newvolim_api_contracts::WebSocketRouteContract,
    R::ServerTextMessage: DeserializeOwned,
{
    serde_json::from_str(text).map_err(|error| error.to_string())
}

pub(crate) trait WebSocketBinaryEncode {
    fn encode_for_socket(&self) -> Result<Vec<u8>, String>;
}

pub(crate) trait WebSocketBinaryDecode: Sized {
    fn decode_from_socket(bytes: &[u8]) -> Result<Self, String>;
}

impl WebSocketBinaryEncode for newvolim_protocol::FrameSocketBinaryCommand {
    fn encode_for_socket(&self) -> Result<Vec<u8>, String> {
        self.encode()
    }
}

impl WebSocketBinaryDecode for newvolim_protocol::BinaryVolumeFrame {
    fn decode_from_socket(bytes: &[u8]) -> Result<Self, String> {
        Self::decode(bytes)
    }
}

pub(crate) fn encode_websocket_binary<R>(
    message: &R::ClientBinaryMessage,
) -> Result<Vec<u8>, String>
where
    R: newvolim_api_contracts::WebSocketRouteContract,
    R::ClientBinaryMessage: WebSocketBinaryEncode,
{
    message.encode_for_socket()
}

pub(crate) fn decode_websocket_binary<R>(bytes: &[u8]) -> Result<R::ServerBinaryMessage, String>
where
    R: newvolim_api_contracts::WebSocketRouteContract,
    R::ServerBinaryMessage: WebSocketBinaryDecode,
{
    R::ServerBinaryMessage::decode_from_socket(bytes)
}

pub(crate) trait JsonRoute: newvolim_api_contracts::RouteContract
where
    Self::Path: Serialize,
    Self::Query: Serialize,
    Self::Body: Serialize,
    Self::Response: DeserializeOwned,
{
}

impl<R> JsonRoute for R
where
    R: newvolim_api_contracts::TypedJsonRouteContract,
    R::Path: Serialize,
    R::Query: Serialize,
    R::Body: Serialize,
    R::Response: DeserializeOwned,
{
}

pub(crate) fn route_path<R: newvolim_api_contracts::RouteContract>(
    origin: &str,
    parameters: &R::Path,
) -> String {
    let path = newvolim_api_contracts::render_path::<R>(parameters)
        .expect("browser route parameters match the contract");
    format!("{}{path}", origin.trim_end_matches('/'))
}

pub(super) fn empty_route_path<R>(origin: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = newvolim_protocol::NoParameters>,
{
    route_path::<R>(origin, &newvolim_protocol::NoParameters {})
}

pub(super) fn dataset_route_path<R>(origin: &str, dataset: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::DatasetPath>,
{
    route_path::<R>(
        origin,
        &endpoints::DatasetPath {
            dataset: dataset.into(),
        },
    )
}

pub(super) fn dataset_label_route_path<R>(origin: &str, dataset: &str, label: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::DatasetLabelPath>,
{
    route_path::<R>(
        origin,
        &endpoints::DatasetLabelPath {
            dataset: dataset.into(),
            label: label.into(),
        },
    )
}

pub(super) fn dataset_objects_route_path<R>(origin: &str, dataset: &str, objects: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::DatasetObjectsPath>,
{
    route_path::<R>(
        origin,
        &endpoints::DatasetObjectsPath {
            dataset: dataset.into(),
            objects: objects.into(),
        },
    )
}

pub(super) fn dataset_layer_route_path<R>(origin: &str, dataset: &str, layer: u64) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::DatasetLayerPath>,
{
    route_path::<R>(
        origin,
        &endpoints::DatasetLayerPath {
            dataset: dataset.into(),
            layer,
        },
    )
}

pub(super) fn job_route_path<R>(origin: &str, id: &str) -> String
where
    R: newvolim_api_contracts::RouteContract<Path = endpoints::JobPath>,
{
    route_path::<R>(origin, &endpoints::JobPath { id: id.into() })
}
