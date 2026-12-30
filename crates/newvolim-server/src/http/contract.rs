use std::{convert::Infallible, future::Future};

use axum::{
    extract::{ws::WebSocketUpgrade, ConnectInfo, Extension, Path as AxumPath, Query, State},
    handler::{Handler, HandlerService},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use bytes::Bytes;
use tower_http::compression::{CompressionLayer, CompressionLevel};

use crate::{
    auth_store::Identity, http::error::CanonicalApiError, server_services::register_contract_method,
};

pub(crate) trait ContractRouterExt<S> {
    fn bound_json_route<R, H, T>(self, handler: H) -> Self
    where
        R: newvolim_api_contracts::TypedJsonRouteContract<Error = newvolim_protocol::ApiProblem>,
        R::Query: serde::de::DeserializeOwned,
        R::Body: serde::de::DeserializeOwned,
        R::Response: serde::Serialize,
        H: TypedContractHandler<R, S, T>,
        T: 'static;

    /// [`Self::bound_json_route`] with its own request body limit, counted after request
    /// decompression (the router inflates `Content-Encoding` request bodies as a stream).
    fn bound_json_limited_route<R, H, T>(self, handler: H, limit: usize) -> Self
    where
        R: newvolim_api_contracts::TypedJsonRouteContract<Error = newvolim_protocol::ApiProblem>,
        R::Query: serde::de::DeserializeOwned,
        R::Body: serde::de::DeserializeOwned,
        R::Response: serde::Serialize,
        H: TypedContractHandler<R, S, T>,
        T: 'static;

    fn bound_transport_route<R, H, T>(self, handler: H) -> Self
    where
        R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>,
        H: TypedContractHandler<R, S, T>,
        T: 'static;

    fn bound_transport_layered_route<R, H, T, L>(self, handler: H, layer: L) -> Self
    where
        R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>,
        H: TypedContractHandler<R, S, T>,
        T: 'static,
        L: tower::Layer<HandlerService<H, T, S>> + Clone + Send + Sync + 'static,
        L::Service:
            tower::Service<axum::extract::Request, Error = Infallible> + Clone + Send + 'static,
        <L::Service as tower::Service<axum::extract::Request>>::Response: IntoResponse,
        <L::Service as tower::Service<axum::extract::Request>>::Future: Send;
}

impl<S> ContractRouterExt<S> for Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    fn bound_json_route<R, H, T>(self, handler: H) -> Self
    where
        R: newvolim_api_contracts::TypedJsonRouteContract<Error = newvolim_protocol::ApiProblem>,
        R::Query: serde::de::DeserializeOwned,
        R::Body: serde::de::DeserializeOwned,
        R::Response: serde::Serialize,
        H: TypedContractHandler<R, S, T>,
        T: 'static,
    {
        // JSON is intentionally the readable control-plane representation.  Compression belongs
        // to that representation boundary rather than to each individual endpoint, otherwise a
        // newly added large catalog/table response silently ships uncompressed. Tower's default
        // predicate skips tiny and already-compressed bodies.
        register_contract_method::<R, _, T, S>(
            self,
            Handler::layer(
                handler,
                CompressionLayer::new()
                    .gzip(true)
                    .zstd(true)
                    .quality(CompressionLevel::Fastest),
            ),
        )
    }

    fn bound_json_limited_route<R, H, T>(self, handler: H, limit: usize) -> Self
    where
        R: newvolim_api_contracts::TypedJsonRouteContract<Error = newvolim_protocol::ApiProblem>,
        R::Query: serde::de::DeserializeOwned,
        R::Body: serde::de::DeserializeOwned,
        R::Response: serde::Serialize,
        H: TypedContractHandler<R, S, T>,
        T: 'static,
    {
        register_contract_method::<R, _, T, S>(
            self,
            Handler::layer(
                handler,
                tower::ServiceBuilder::new()
                    .layer(
                        CompressionLayer::new()
                            .gzip(true)
                            .zstd(true)
                            .quality(CompressionLevel::Fastest),
                    )
                    .layer(axum::extract::DefaultBodyLimit::max(limit)),
            ),
        )
    }

    fn bound_transport_route<R, H, T>(self, handler: H) -> Self
    where
        R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>,
        H: TypedContractHandler<R, S, T>,
        T: 'static,
    {
        register_contract_method::<R, H, T, S>(self, handler)
    }

    fn bound_transport_layered_route<R, H, T, L>(self, handler: H, layer: L) -> Self
    where
        R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>,
        H: TypedContractHandler<R, S, T>,
        T: 'static,
        L: tower::Layer<HandlerService<H, T, S>> + Clone + Send + Sync + 'static,
        L::Service:
            tower::Service<axum::extract::Request, Error = Infallible> + Clone + Send + 'static,
        <L::Service as tower::Service<axum::extract::Request>>::Response: IntoResponse,
        <L::Service as tower::Service<axum::extract::Request>>::Future: Send,
    {
        register_contract_method::<R, _, T, S>(self, Handler::layer(handler, layer))
    }
}

pub(crate) trait ContractOutput<R: newvolim_api_contracts::RouteContract> {}

impl<R> ContractOutput<R> for Json<R::Response> where R: newvolim_api_contracts::RouteContract {}

impl<R> ContractOutput<R> for Result<Json<R::Response>, CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>
{
}

impl<R> ContractOutput<R> for (StatusCode, Json<R::Response>) where
    R: newvolim_api_contracts::RouteContract
{
}

impl<R> ContractOutput<R> for Result<(StatusCode, Json<R::Response>), CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>
{
}

impl<R> ContractOutput<R> for (HeaderMap, Json<R::Response>) where
    R: newvolim_api_contracts::RouteContract
{
}

impl<R> ContractOutput<R> for Result<(HeaderMap, Json<R::Response>), CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<Error = newvolim_protocol::ApiProblem>
{
}

impl<R> ContractOutput<R> for Result<StatusCode, CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<
        Response = newvolim_protocol::NoParameters,
        Error = newvolim_protocol::ApiProblem,
    >
{
}

impl<R> ContractOutput<R> for Response where R: newvolim_api_contracts::WebSocketRouteContract {}

/// Conditional typed routes still own their declared JSON success representation, but a matching
/// validator has no response body. The handler therefore needs the framework response solely for
/// the HTTP 304 branch; the route contract continues to type its ordinary body and errors.
impl<R> ContractOutput<R> for Result<Response, CanonicalApiError> where
    R: newvolim_api_contracts::TypedJsonRouteContract<Error = newvolim_protocol::ApiProblem>
{
}

pub(crate) trait TypedContractHandler<R, S, T>: Handler<T, S>
where
    R: newvolim_api_contracts::RouteContract,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, WebSocketUpgrade, State<A>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(WebSocketUpgrade, State<A>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, WebSocketUpgrade, State<A>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            Extension<Identity>,
            AxumPath<R::HandlerPath>,
            Query<R::Query>,
            Bytes,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Body = Vec<u8>>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(
            State<A>,
            Extension<Identity>,
            AxumPath<R::HandlerPath>,
            Query<R::Query>,
            Bytes,
        ) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                Extension<Identity>,
                AxumPath<R::HandlerPath>,
                Query<R::Query>,
                Bytes,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, AxumPath<R::HandlerPath>, Bytes)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Query = newvolim_protocol::NoParameters,
        Body = Vec<u8>,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>, Bytes) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, AxumPath<R::HandlerPath>, Bytes), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            Extension<Identity>,
            AxumPath<R::HandlerPath>,
            HeaderMap,
            Bytes,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<
        Query = newvolim_protocol::NoParameters,
        Body = Vec<u8>,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Extension<Identity>, AxumPath<R::HandlerPath>, HeaderMap, Bytes) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                Extension<Identity>,
                AxumPath<R::HandlerPath>,
                HeaderMap,
                Bytes,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out> TypedContractHandler<R, S, ((),)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Clone + Send + Sync + 'static + Handler<((),), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>) -> Fut + Clone + Send + Sync + 'static + Handler<(M, State<A>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>, HeaderMap)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, HeaderMap) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, HeaderMap), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, ConnectInfo<std::net::SocketAddr>, HeaderMap)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, ConnectInfo<std::net::SocketAddr>, HeaderMap) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, ConnectInfo<std::net::SocketAddr>, HeaderMap), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>, Extension<Identity>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Extension<Identity>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, Extension<Identity>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, Extension<Identity>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Extension<Identity>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, Extension<Identity>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, Extension<Identity>, AxumPath<R::HandlerPath>)> for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Extension<Identity>, AxumPath<R::HandlerPath>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, Extension<Identity>, AxumPath<R::HandlerPath>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            Extension<Identity>,
            AxumPath<R::HandlerPath>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Extension<Identity>, AxumPath<R::HandlerPath>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                Extension<Identity>,
                AxumPath<R::HandlerPath>,
                Json<R::Body>,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            Option<Extension<Identity>>,
            AxumPath<R::HandlerPath>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(
            State<A>,
            Option<Extension<Identity>>,
            AxumPath<R::HandlerPath>,
            Json<R::Body>,
        ) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                Option<Extension<Identity>>,
                AxumPath<R::HandlerPath>,
                Json<R::Body>,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>, AxumPath<R::HandlerPath>)>
    for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, AxumPath<R::HandlerPath>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>, Query<R::Query>)> for F
where
    R: newvolim_api_contracts::RouteContract<Path = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Query<R::Query>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, Query<R::Query>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, AxumPath<R::HandlerPath>, Query<R::Query>)> for F
where
    R: newvolim_api_contracts::RouteContract<Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>, Query<R::Query>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, AxumPath<R::HandlerPath>, Query<R::Query>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

/// Conditional GET routes read their validators (`If-None-Match`) from the request headers.
impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            AxumPath<R::HandlerPath>,
            Query<R::Query>,
            HeaderMap,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>, Query<R::Query>, HeaderMap) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                AxumPath<R::HandlerPath>,
                Query<R::Query>,
                HeaderMap,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<A>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            ConnectInfo<std::net::SocketAddr>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, ConnectInfo<std::net::SocketAddr>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                ConnectInfo<std::net::SocketAddr>,
                Json<R::Body>,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<A>, AxumPath<R::HandlerPath>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<A>, AxumPath<R::HandlerPath>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, A, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<A>,
            AxumPath<R::HandlerPath>,
            Query<R::Query>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<A>, AxumPath<R::HandlerPath>, Query<R::Query>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<A>,
                AxumPath<R::HandlerPath>,
                Query<R::Query>,
                Json<R::Body>,
            ),
            S,
        >,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}
