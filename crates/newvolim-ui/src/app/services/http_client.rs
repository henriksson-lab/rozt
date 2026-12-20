//! Contract-bound browser HTTP transport service.
//!
//! Raw URL requests are deliberately private to this module.  Callers must present a
//! [`RouteTarget`], so path, query, body, and response types all come from one shared route
//! declaration.

use crate::app::core::browser_error::js_error;
use crate::transport::render::view_scope;
use crate::transport::retry::{TransportFailureClass, TransportRetryState};
use leptos::prelude::window;
use newvolim_cache::{FetchFailure, FetchFailureKind};
use wasm_bindgen::JsCast;

#[derive(Clone, Debug)]
pub(in crate::app) enum RouteClientError<E> {
    Contract(String),
    Transport {
        method: &'static str,
        url: String,
        message: String,
    },
    Decode {
        method: &'static str,
        url: String,
        status: u16,
        message: String,
    },
    Status {
        method: &'static str,
        url: String,
        status: u16,
        problem: E,
    },
}

impl<E> From<String> for RouteClientError<E> {
    fn from(message: String) -> Self {
        Self::Contract(message)
    }
}

impl<E> RouteClientError<E> {
    /// Classify transport retry without flattening typed route failures into strings.  Contract,
    /// decode and ordinary 4xx failures are deterministic for this request and must surface
    /// immediately; network failures and explicitly transient HTTP statuses may be retried.
    pub(in crate::app) const fn failure_class(&self) -> TransportFailureClass {
        match self {
            Self::Transport { .. } => TransportFailureClass::Network,
            Self::Status { status, .. } => TransportFailureClass::HttpStatus(*status),
            Self::Contract(_) => TransportFailureClass::Contract,
            // A malformed successful response is permanent, while an explicitly transient HTTP
            // status remains retryable even when its problem body could not be decoded.
            Self::Decode { status, .. } => TransportFailureClass::response_decode(*status),
        }
    }

    pub(in crate::app) const fn fetch_failure_kind(&self) -> FetchFailureKind {
        self.failure_class().fetch_failure_kind()
    }

    /// Delay before retrying this failure, or `None` when it must surface: server overload
    /// (429/503) backs off on its own long budget, other transient failures on the short one.
    pub(in crate::app) fn retry_delay(&self, retry: &mut TransportRetryState) -> Option<u32> {
        retry.retry_delay_for(self.failure_class())
    }
}

impl<E: std::fmt::Debug> std::fmt::Display for RouteClientError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contract(message) => formatter.write_str(message),
            Self::Transport {
                method,
                url,
                message,
            } => {
                write!(formatter, "{method} {url}: {message}")
            }
            Self::Decode {
                method,
                url,
                status,
                message,
            } => {
                write!(formatter, "{method} {url}: HTTP {status}: {message}")
            }
            Self::Status {
                method,
                url,
                status,
                problem,
            } => {
                write!(formatter, "{method} {url}: HTTP {status}: {problem:?}")
            }
        }
    }
}

impl<E: std::fmt::Debug> RouteClientError<E> {
    pub(in crate::app) fn fetch_failure(&self) -> FetchFailure {
        FetchFailure::new(self.fetch_failure_kind(), self.to_string())
    }
}

fn csrf_token() -> Option<String> {
    window()
        .document()?
        .dyn_into::<web_sys::HtmlDocument>()
        .ok()?
        .cookie()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|item| item.strip_prefix("rozt_csrf=").map(str::to_owned))
}

/// JSON request bodies of at least this many bytes are sent gzip-compressed
/// (`Content-Encoding: gzip`; the server inflates them before its body limit applies).
const COMPRESSED_REQUEST_MIN_BYTES: usize = 16 * 1024;

/// gzip at a middling level: view snapshots of a few MB compress in tens of milliseconds.
fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(bytes.len() / 4),
        flate2::Compression::new(5),
    );
    encoder.write_all(bytes)?;
    encoder.finish()
}

/// The JSON body of a request; large bodies are gzip-compressed.
fn json_request_body(body: &(impl serde::Serialize + ?Sized)) -> Result<(Vec<u8>, bool), String> {
    let bytes = serde_json::to_vec(body).map_err(|error| error.to_string())?;
    if bytes.len() < COMPRESSED_REQUEST_MIN_BYTES {
        return Ok((bytes, false));
    }
    let packed = gzip(&bytes).map_err(|error| error.to_string())?;
    Ok(if packed.len() < bytes.len() { (packed, true) } else { (bytes, false) })
}

trait JsonBody {
    fn json_body(
        self,
        body: &(impl serde::Serialize + ?Sized),
    ) -> Result<gloo_net::http::Request, String>;
}

impl JsonBody for gloo_net::http::RequestBuilder {
    fn json_body(
        self,
        body: &(impl serde::Serialize + ?Sized),
    ) -> Result<gloo_net::http::Request, String> {
        let (bytes, compressed) = json_request_body(body)?;
        let request = self.header("Content-Type", "application/json");
        let request = if compressed { request.header("Content-Encoding", "gzip") } else { request };
        request.body(bytes).map_err(|error| error.to_string())
    }
}

fn view_get(url: &str) -> gloo_net::http::RequestBuilder {
    gloo_net::http::Request::get(url).header("x-rozt-view", &view_scope())
}

fn mutation_request(request: gloo_net::http::RequestBuilder) -> gloo_net::http::RequestBuilder {
    let request = request.header("x-rozt-view", &view_scope());
    match csrf_token() {
        Some(token) => request.header("x-rozt-csrf", &token),
        None => request,
    }
}

fn transport_error<E>(
    method: &'static str,
    url: &str,
    error: impl std::fmt::Display,
) -> RouteClientError<E> {
    RouteClientError::Transport {
        method,
        url: url.to_owned(),
        message: error.to_string(),
    }
}

fn media_type_matches(expected: &str, actual: &str) -> bool {
    let actual = actual.split(';').next().unwrap_or(actual).trim();
    let expected = expected.split(';').next().unwrap_or(expected).trim();
    expected == "*/*"
        || expected == actual
        || expected
            .strip_suffix("/*")
            .is_some_and(|prefix| actual.starts_with(&format!("{prefix}/")))
}

fn validate_response_content<E>(
    method: &'static str,
    url: &str,
    status: u16,
    expected: newvolim_api_contracts::WireContentType,
    actual: Option<String>,
) -> Result<(), RouteClientError<E>> {
    let matches = match (expected, actual.as_deref()) {
        (newvolim_api_contracts::WireContentType::Json, Some(actual)) => {
            media_type_matches("application/json", actual)
        }
        (newvolim_api_contracts::WireContentType::Binary(expected), Some(actual)) => {
            media_type_matches(expected, actual)
        }
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: format!("response Content-Type {actual:?} does not match {expected:?}"),
        })
    }
}

pub(in crate::app) fn download_bytes(bytes: &[u8], filename: &str) -> Result<(), String> {
    let array = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::new();
    parts.push(&array);
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts).map_err(js_error)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(js_error)?;
    let document = window().document().ok_or("browser has no document")?;
    let anchor = document
        .create_element("a")
        .map_err(js_error)?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "could not create a download link".to_owned())?;
    anchor.set_href(&url);
    anchor.set_download(filename);
    anchor.click();
    web_sys::Url::revoke_object_url(&url).map_err(js_error)
}

async fn send_json<R>(
    method: &'static str,
    request: gloo_net::http::Request,
    url: &str,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let response = request
        .send()
        .await
        .map_err(|error| RouteClientError::Transport {
            method,
            url: url.to_owned(),
            message: error.to_string(),
        })?;
    let status = response.status();
    if !response.ok() {
        let text = response
            .text()
            .await
            .map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: error.to_string(),
            })?;
        let problem =
            serde_json::from_str::<R::Error>(&text).map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: format!("invalid error response: {error}"),
            })?;
        return Err(RouteClientError::Status {
            method,
            url: url.to_owned(),
            status,
            problem,
        });
    }
    validate_response_content::<R::Error>(
        method,
        url,
        status,
        R::RESPONSE_CONTENT,
        response.headers().get("content-type"),
    )?;
    response
        .json::<R::Response>()
        .await
        .map_err(|error| RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: error.to_string(),
        })
}

pub(in crate::app) async fn get_route<R>(
    target: &crate::transport::core::RouteTarget<R>,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::GetRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = view_get(url)
        .build()
        .map_err(|error| RouteClientError::Transport {
            method: "GET",
            url: url.to_owned(),
            message: error.to_string(),
        })?;
    send_json::<R>("GET", request, url).await
}

pub(in crate::app) async fn get_route_abortable<R>(
    target: &crate::transport::core::RouteTarget<R>,
    signal: &web_sys::AbortSignal,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::GetRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = view_get(url)
        .abort_signal(Some(signal))
        .build()
        .map_err(|error| RouteClientError::Transport {
            method: "GET",
            url: url.to_owned(),
            message: error.to_string(),
        })?;
    send_json::<R>("GET", request, url).await
}

pub(in crate::app) async fn post_route<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::PostRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::post(url))
        .json_body(body)
        .map_err(|error| transport_error("POST", url, error))?;
    send_json::<R>("POST", request, url).await
}

pub(in crate::app) async fn put_route<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::PutRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::put(url))
        .json_body(body)
        .map_err(|error| transport_error("PUT", url, error))?;
    send_json::<R>("PUT", request, url).await
}

pub(in crate::app) async fn patch_route<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::PatchRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::patch(url))
        .json_body(body)
        .map_err(|error| transport_error("PATCH", url, error))?;
    send_json::<R>("PATCH", request, url).await
}

pub(in crate::app) async fn patch_route_abortable<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
    signal: &web_sys::AbortSignal,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::PatchRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::patch(url))
        .abort_signal(Some(signal))
        .json_body(body)
        .map_err(|error| transport_error("PATCH", url, error))?;
    send_json::<R>("PATCH", request, url).await
}

pub(in crate::app) async fn delete_route<R>(
    target: &crate::transport::core::RouteTarget<R>,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::DeleteRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::delete(url))
        .build()
        .map_err(|error| transport_error("DELETE", url, error))?;
    send_json::<R>("DELETE", request, url).await
}

pub(in crate::app) async fn delete_route_abortable<R>(
    target: &crate::transport::core::RouteTarget<R>,
    signal: &web_sys::AbortSignal,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::DeleteRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::delete(url))
        .abort_signal(Some(signal))
        .build()
        .map_err(|error| transport_error("DELETE", url, error))?;
    send_json::<R>("DELETE", request, url).await
}

async fn send_bytes<R>(
    method: &'static str,
    request: gloo_net::http::Request,
    url: &str,
) -> Result<Vec<u8>, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>,
    R::Error: serde::de::DeserializeOwned,
{
    let response = request
        .send()
        .await
        .map_err(|error| transport_error(method, url, error))?;
    let status = response.status();
    if !response.ok() {
        let text = response
            .text()
            .await
            .map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: error.to_string(),
            })?;
        let problem =
            serde_json::from_str::<R::Error>(&text).map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: format!("invalid error response: {error}"),
            })?;
        return Err(RouteClientError::Status {
            method,
            url: url.to_owned(),
            status,
            problem,
        });
    }
    validate_response_content::<R::Error>(
        method,
        url,
        status,
        R::RESPONSE_CONTENT,
        response.headers().get("content-type"),
    )?;
    response
        .binary()
        .await
        .map_err(|error| RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: error.to_string(),
        })
}

/// Binary route response without the eager browser `ArrayBuffer` -> Rust `Vec<u8>` copy.
///
/// Large scientific replies can transfer this buffer to a decode worker.  Keeping the typed
/// route validation here ensures the worker is a compute boundary, not a second HTTP authority.
pub(in crate::app) async fn post_route_array_buffer<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
) -> Result<js_sys::ArrayBuffer, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>
        + newvolim_api_contracts::PostRouteContract,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::post(url))
        .json_body(body)
        .map_err(|error| transport_error("POST", url, error))?;
    send_array_buffer::<R>("POST", request, url).await
}

/// A content-addressed binary `GET`. No view-session or CSRF header is sent: the URL alone names
/// the bytes, so the browser HTTP cache can answer it for any tab, view or image instance.
pub(in crate::app) async fn get_content_route_array_buffer<R>(
    target: &crate::transport::core::RouteTarget<R>,
) -> Result<js_sys::ArrayBuffer, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Body = (), Response = Vec<u8>>
        + newvolim_api_contracts::GetRouteContract,
    R::Query: serde::Serialize,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = gloo_net::http::Request::get(url)
        .build()
        .map_err(|error| transport_error("GET", url, error))?;
    send_array_buffer::<R>("GET", request, url).await
}

async fn send_array_buffer<R>(
    method: &'static str,
    request: gloo_net::http::Request,
    url: &str,
) -> Result<js_sys::ArrayBuffer, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>,
    R::Error: serde::de::DeserializeOwned,
{
    let response = request
        .send()
        .await
        .map_err(|error| transport_error(method, url, error))?;
    let status = response.status();
    if !response.ok() {
        let text = response
            .text()
            .await
            .map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: error.to_string(),
            })?;
        let problem =
            serde_json::from_str::<R::Error>(&text).map_err(|error| RouteClientError::Decode {
                method,
                url: url.to_owned(),
                status,
                message: format!("invalid error response: {error}"),
            })?;
        return Err(RouteClientError::Status {
            method,
            url: url.to_owned(),
            status,
            problem,
        });
    }
    validate_response_content::<R::Error>(
        method,
        url,
        status,
        R::RESPONSE_CONTENT,
        response.headers().get("content-type"),
    )?;
    let response: web_sys::Response = response.into();
    let promise = response
        .array_buffer()
        .map_err(|error| RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: js_error(error),
        })?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(|error| RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: js_error(error),
        })?
        .dyn_into::<js_sys::ArrayBuffer>()
        .map_err(|_| RouteClientError::Decode {
            method,
            url: url.to_owned(),
            status,
            message: "binary response did not resolve to an ArrayBuffer".to_owned(),
        })
}

pub(in crate::app) async fn get_route_bytes<R>(
    target: &crate::transport::core::RouteTarget<R>,
) -> Result<Vec<u8>, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Body = (), Response = Vec<u8>>
        + newvolim_api_contracts::GetRouteContract,
    R::Query: serde::Serialize,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = view_get(url)
        .build()
        .map_err(|error| transport_error("GET", url, error))?;
    send_bytes::<R>("GET", request, url).await
}

pub(in crate::app) async fn post_route_bytes<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
) -> Result<Vec<u8>, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>
        + newvolim_api_contracts::PostRouteContract,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::post(url))
        .json_body(body)
        .map_err(|error| transport_error("POST", url, error))?;
    send_bytes::<R>("POST", request, url).await
}

pub(in crate::app) async fn post_route_bytes_abortable<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
    signal: &web_sys::AbortSignal,
) -> Result<Vec<u8>, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>
        + newvolim_api_contracts::PostRouteContract,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::post(url))
        .abort_signal(Some(signal))
        .json_body(body)
        .map_err(|error| transport_error("POST", url, error))?;
    send_bytes::<R>("POST", request, url).await
}

pub(in crate::app) async fn post_route_abortable<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: &R::Body,
    signal: &web_sys::AbortSignal,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: crate::transport::core::JsonRoute + newvolim_api_contracts::PostRouteContract,
    R::Path: serde::Serialize,
    R::Query: serde::Serialize,
    R::Body: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let request = mutation_request(gloo_net::http::Request::post(url))
        .abort_signal(Some(signal))
        .json_body(body)
        .map_err(|error| transport_error("POST", url, error))?;
    send_json::<R>("POST", request, url).await
}

async fn send_binary_json<R>(
    method: &'static str,
    request: gloo_net::http::RequestBuilder,
    target: &crate::transport::core::RouteTarget<R>,
    body: Vec<u8>,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Body = Vec<u8>>,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    let url = target.as_str();
    let content_type = match R::REQUEST_CONTENT {
        newvolim_api_contracts::WireContentType::Binary(content_type) => content_type,
        other => {
            return Err(RouteClientError::Contract(format!(
                "{method} {url}: route declares non-binary request content {other:?}"
            )));
        }
    };
    let request = request
        .header("Content-Type", content_type)
        .body(body)
        .map_err(|error| transport_error(method, url, error))?;
    send_json::<R>(method, request, url).await
}

pub(in crate::app) async fn put_route_binary<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: Vec<u8>,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Body = Vec<u8>>
        + newvolim_api_contracts::PutRouteContract,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    send_binary_json(
        "PUT",
        mutation_request(gloo_net::http::Request::put(target.as_str())),
        target,
        body,
    )
    .await
}

pub(in crate::app) async fn patch_route_binary<R>(
    target: &crate::transport::core::RouteTarget<R>,
    body: Vec<u8>,
) -> Result<R::Response, RouteClientError<R::Error>>
where
    R: newvolim_api_contracts::RouteContract<Body = Vec<u8>>
        + newvolim_api_contracts::PatchRouteContract,
    R::Query: serde::Serialize,
    R::Response: serde::de::DeserializeOwned,
    R::Error: serde::de::DeserializeOwned,
{
    send_binary_json(
        "PATCH",
        mutation_request(gloo_net::http::Request::patch(target.as_str())),
        target,
        body,
    )
    .await
}

pub(in crate::app) async fn retire_source_stream(
    origin: &str,
    dataset: &str,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    through_generation: Option<u64>,
) -> Result<(), String> {
    let target = crate::transport::core::route_target::<
        newvolim_api_contracts::endpoints::PortableSourceStreamRetire,
    >(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.into(),
        },
        &newvolim_protocol::RenderStreamRetireQuery {
            render_client,
            render_stream,
            through_generation,
        },
    )?;
    let _: newvolim_protocol::NoParameters = delete_route(&target)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}
