use crate::http::{
    contract::ContractOutput,
    error::{canonical_internal, CanonicalApiError},
};
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue},
    response::{IntoResponse, Response},
};

/// Response extension of a content-addressed route: its URL names immutable content, so the
/// route's own `Cache-Control` stands instead of the server-wide `no-cache` API policy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContentAddressedResponse;

/// A binary HTTP response whose media type is checked against the route's shared contract.
///
/// Keeping the route marker in the output type makes a contract media-type change break (or,
/// for wildcard contracts, reject) the handler at the response construction boundary.  It also
/// supports streaming bodies without reopening the old `Response` escape hatch.
pub(crate) struct BinaryRouteResponse<R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>>
{
    response: Response,
    route: std::marker::PhantomData<R>,
}

impl<R> BinaryRouteResponse<R>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>,
{
    pub(crate) fn from_parts<const N: usize>(
        headers: [(HeaderName, HeaderValue); N],
        bytes: Vec<u8>,
    ) -> Result<Self, CanonicalApiError> {
        Self::from_body_parts(headers, Body::from(bytes))
    }

    pub(crate) fn from_body_parts<const N: usize>(
        headers: [(HeaderName, HeaderValue); N],
        body: Body,
    ) -> Result<Self, CanonicalApiError> {
        let mut response = Response::new(body);
        for (name, value) in headers {
            response.headers_mut().insert(name, value);
        }
        Self::from_response(response)
    }

    pub(crate) fn from_response(response: Response) -> Result<Self, CanonicalApiError> {
        let actual = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                canonical_internal(format!(
                    "{} binary response omitted Content-Type",
                    R::OPERATION_ID
                ))
            })?;
        let newvolim_api_contracts::WireContentType::Binary(declared) = R::RESPONSE_CONTENT else {
            return Err(canonical_internal(format!(
                "{} is not declared as a binary response",
                R::OPERATION_ID
            )));
        };
        let matches = declared == "*/*"
            || declared.strip_suffix('*').map_or_else(
                || actual.eq_ignore_ascii_case(declared),
                |prefix| actual.starts_with(prefix),
            );
        if !matches {
            return Err(canonical_internal(format!(
                "{} returned {actual}, but its contract declares {declared}",
                R::OPERATION_ID
            )));
        }
        Ok(Self {
            response,
            route: std::marker::PhantomData,
        })
    }
}

impl<R> IntoResponse for BinaryRouteResponse<R>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>,
{
    fn into_response(self) -> Response {
        self.response
    }
}

impl<R> ContractOutput<R> for Result<BinaryRouteResponse<R>, CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>
{
}
