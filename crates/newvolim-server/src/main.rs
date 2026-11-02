// Frame service for authorized local datasets.
//
// This is intentionally bound to loopback by default and accepts only canonicalized paths below
// explicitly configured roots. Remote stores, credentials, and multi-tenant authorization are
// separate Stage-3/4 work; they must not be silently inferred from this local service.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

mod access_policy;
mod annotation_snapshot_store;
mod annotation_store;
mod auth_store;
mod batch_backend;
mod catalog_index;
mod collection_store;
mod dataset_identity;
mod dataset_version_store;
mod feature_store;
mod image_group;
mod inspect_job;
pub mod job_definition_catalog;
mod job_review;
pub mod job_runner;
pub mod job_store;
mod model_catalog;
mod movie_job;
mod movie_store;
mod physical_object_store;
mod pyramid_job;
mod sam_mask_store;
mod sam_worker;
mod source_chunk_service;
mod tracking;
mod upload_store;
mod vessel_tracing;
mod view_store;
mod websocket_contract;
use annotation_snapshot_store::AnnotationSnapshotStore;
use annotation_store::{
    AnnotationLayer, AnnotationSaveReport, AnnotationStore, RoiSaveReport, RoiTableSummary,
};
use auth_store::{AuthStore, Identity};
use batch_backend::SlurmBackendConfig;
use catalog_index::CatalogIndex;
use collection_store::CollectionCatalog;
use dataset_version_store::DatasetVersionStore;
use feature_store::FeatureStore;
use job_store::{DatasetPublication, JobOutputRoot, JobStore, ModelJobConfig};
use model_catalog::{BaseModelRuntime, ModelCatalog};
use movie_store::MovieStore;
use newvolim_render::planner::{
    finish_composition, CompositionSemantic, ExecutedComposition, OverlayOwner, RenderBackend,
};
use sam_mask_store::SamMaskStore;
use sam_worker::{SamImage, SamWorker};
use upload_store::{UploadStore, UPLOAD_CHUNK_SIZE};
use view_store::ViewStore;

use axum::{
    body::Body,
    extract::{
        ws::{WebSocket, WebSocketUpgrade},
        ConnectInfo, DefaultBodyLimit, Extension, MatchedPath, Path as AxumPath, Query, State,
    },
    handler::{Handler, HandlerService},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Json, Router,
};

trait ContractRouterExt<S> {
    fn bound_json_route<R, H, T>(self, handler: H) -> Self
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

/// The only method/path registration primitive. It is intentionally not a `Router` extension:
/// production call sites can register contracts only through one of the signature-binding
/// adapters above.
fn register_contract_method<R, H, T, S>(router: Router<S>, handler: H) -> Router<S>
where
    R: newvolim_api_contracts::RouteContract,
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    use newvolim_api_contracts::HttpMethod;
    let method = match R::METHOD {
        HttpMethod::Get => get(handler),
        HttpMethod::Post => post(handler),
        HttpMethod::Put => put(handler),
        HttpMethod::Patch => patch(handler),
        HttpMethod::Delete => delete(handler),
    };
    router.route(R::PATH, method)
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
        register_contract_method::<R, H, T, S>(self, handler)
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

trait ContractOutput<R: newvolim_api_contracts::RouteContract> {}

/// A binary HTTP response whose media type is checked against the route's shared contract.
///
/// Keeping the route marker in the output type makes a contract media-type change break (or,
/// for wildcard contracts, reject) the handler at the response construction boundary.  It also
/// supports streaming bodies without reopening the old `Response` escape hatch.
struct BinaryRouteResponse<R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>> {
    response: Response,
    route: std::marker::PhantomData<R>,
}

impl<R> BinaryRouteResponse<R>
where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>,
{
    fn from_parts<const N: usize>(
        headers: [(HeaderName, HeaderValue); N],
        bytes: Vec<u8>,
    ) -> Result<Self, CanonicalApiError> {
        Self::from_body_parts(headers, Body::from(bytes))
    }

    fn from_body_parts<const N: usize>(
        headers: [(HeaderName, HeaderValue); N],
        body: Body,
    ) -> Result<Self, CanonicalApiError> {
        let mut response = Response::new(body);
        for (name, value) in headers {
            response.headers_mut().insert(name, value);
        }
        Self::from_response(response)
    }

    fn from_response(response: Response) -> Result<Self, CanonicalApiError> {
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

impl<R> ContractOutput<R> for Result<BinaryRouteResponse<R>, CanonicalApiError> where
    R: newvolim_api_contracts::RouteContract<Response = Vec<u8>>
{
}

impl<R> ContractOutput<R> for Response where R: newvolim_api_contracts::WebSocketRouteContract {}

trait TypedContractHandler<R, S, T>: Handler<T, S>
where
    R: newvolim_api_contracts::RouteContract,
{
}

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, WebSocketUpgrade, State<S>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(WebSocketUpgrade, State<S>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, WebSocketUpgrade, State<S>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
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
            State<S>,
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
                State<S>,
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

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, AxumPath<R::HandlerPath>, Bytes)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Query = newvolim_protocol::NoParameters,
        Body = Vec<u8>,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, AxumPath<R::HandlerPath>, Bytes) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, AxumPath<R::HandlerPath>, Bytes), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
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
    F: FnOnce(State<S>, Extension<Identity>, AxumPath<R::HandlerPath>, HeaderMap, Bytes) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<S>,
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

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>) -> Fut + Clone + Send + Sync + 'static + Handler<(M, State<S>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>, HeaderMap)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, HeaderMap) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, HeaderMap), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, ConnectInfo<std::net::SocketAddr>, HeaderMap)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, ConnectInfo<std::net::SocketAddr>, HeaderMap) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, ConnectInfo<std::net::SocketAddr>, HeaderMap), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>, Extension<Identity>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
        Body = (),
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Extension<Identity>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, Extension<Identity>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, Extension<Identity>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Extension<Identity>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, Extension<Identity>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, Extension<Identity>, AxumPath<R::HandlerPath>)> for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Extension<Identity>, AxumPath<R::HandlerPath>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, Extension<Identity>, AxumPath<R::HandlerPath>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
            Extension<Identity>,
            AxumPath<R::HandlerPath>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Extension<Identity>, AxumPath<R::HandlerPath>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<S>,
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

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
            Option<Extension<Identity>>,
            AxumPath<R::HandlerPath>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(
            State<S>,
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
                State<S>,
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

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>, AxumPath<R::HandlerPath>)> for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, AxumPath<R::HandlerPath>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, AxumPath<R::HandlerPath>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>, Query<R::Query>)> for F
where
    R: newvolim_api_contracts::RouteContract<Path = newvolim_protocol::NoParameters, Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Query<R::Query>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, Query<R::Query>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, AxumPath<R::HandlerPath>, Query<R::Query>)> for F
where
    R: newvolim_api_contracts::RouteContract<Body = ()>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, AxumPath<R::HandlerPath>, Query<R::Query>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, AxumPath<R::HandlerPath>, Query<R::Query>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M> TypedContractHandler<R, S, (M, State<S>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<
        Path = newvolim_protocol::NoParameters,
        Query = newvolim_protocol::NoParameters,
    >,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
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
    F: FnOnce(State<S>, ConnectInfo<std::net::SocketAddr>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<S>,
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

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<R, S, (M, State<S>, AxumPath<R::HandlerPath>, Json<R::Body>)> for F
where
    R: newvolim_api_contracts::RouteContract<Query = newvolim_protocol::NoParameters>,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, AxumPath<R::HandlerPath>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<(M, State<S>, AxumPath<R::HandlerPath>, Json<R::Body>), S>,
    Fut: Future<Output = Out> + Send + 'static,
    Out: ContractOutput<R> + IntoResponse,
    M: 'static,
{
}

impl<R, S, F, Fut, Out, M>
    TypedContractHandler<
        R,
        S,
        (
            M,
            State<S>,
            AxumPath<R::HandlerPath>,
            Query<R::Query>,
            Json<R::Body>,
        ),
    > for F
where
    R: newvolim_api_contracts::RouteContract,
    S: Clone + Send + Sync + 'static,
    F: FnOnce(State<S>, AxumPath<R::HandlerPath>, Query<R::Query>, Json<R::Body>) -> Fut
        + Clone
        + Send
        + Sync
        + 'static
        + Handler<
            (
                M,
                State<S>,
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
use blockflow::sam::{apply_binary_mask_strokes, MaskRasterShape, Sam2Variant};
use bytes::Bytes;
use clap::{Parser, Subcommand, ValueEnum};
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
        composite_scene_overlays, demand_scene_plan_only, empty_scene_frame,
        execute_portable_render_plan, palace_annotation_primitives, planned_scene_route_frame,
        portable_plane_crop_rgba, portable_plane_line_profile, portable_plane_tile_png,
        portable_pyramid_shapes_xyz, portable_xy_crop_rgba, portable_xy_tile_png,
        rgba_over_black_rgb, scene_render_plan, source_chunk_plan_only, ChannelStateInput,
        ChannelStateInputExt, NativePortableDrawRequest, RouteRenderer,
    },
    session::{DatasetPixels, LayerChannelSummary, LocalSession, PortableRendererContext},
};
use newvolim_protocol::{
    decode_sam_mask_patch, encode_sam_preview_binary, encode_source_chunks_binary, AccessClass,
    AnnotationLayerCreateRequest, AnnotationSaveTarget, AnnotationSceneQuery, AnnotationSnapshot,
    AnnotationSnapshotCreate, AnnotationSnapshotSummary, AuthSession, BinaryVolumeFrame,
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest,
    CatalogDirectoryList, CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus,
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, ChannelEdit, CompatibilityIssue,
    CompatibleJobDefinition, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    CreateJobLaunchDraftRequest, DatasetCatalogMetadata, DatasetCompatibility, DatasetId,
    DatasetImageDescriptor, DatasetInputRef, DatasetKind, DatasetList, DatasetListEntry,
    DatasetLocator, DatasetRecord, DatasetVersion, FrameCacheTelemetry, FrameCodec, FrameProgress,
    FrameRenderer, FrameRequest, FrameSocketControlReply, FrameSocketRequest as SocketRequest,
    FrameTimings, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest,
    ImageInstanceOrderEdit, ImageInstanceTransformEdit, ImageMetadataKeySummary,
    ImageMetadataPatchOperation, ImageMetadataPatchResult, ImageMetadataPatchStatus, JobBatchMode,
    JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityRequest,
    JobCompatibilityResult, JobDefinitionContractSummary, JobDefinitionId, JobDefinitionVersion,
    JobDetail, JobEventPage, JobInputContract, JobInputSelection, JobLabelPreviewSummary,
    JobLaunchDraft, JobLogSlice, JobOutputContract, JobOutputRootSummary, JobOutputTarget,
    JobRunProgress, JobSubmission, JobSummary, LabelTileQuery, LayerVisibility, LoginRequest,
    ModelAliasRequest, ModelArchiveRequest, ModelTrainingScope, MovieProject, MovieProjectCreate,
    MovieProjectSummary, MovieProjectUpdate, MovieRenderJobPayload, ObjectOverlayRequest,
    ObjectsQuery, OperationPolicy, OrthogonalPlane, PatchJobLaunchDraftRequest, PlateDetail,
    PlateField, PlateListEntry, PlateTrackingResult, PlateWell, RenderView,
    RequestedOutputPlacement, ResolvedDatasetBindings, SamAcceptMode, SamAcceptRequest,
    SamAcceptResponse, SamMaskCandidate, SamMaskMode, SamMaskSessionCreate, SamMaskSessionState,
    SamMaskShape, SamMaskStroke, SamPreviewRequest, SamPreviewResponse, SamPromptSet,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamPropagationStatus, SamRleMask, SamWorkArea, SamWorkAreaCreate, SamWorkAreaImageRecipe,
    SamWorkAreaPublishedResult, SamWorkAreaUpdate, SceneChunksRequest, ScenePlanParameters,
    ScenePlanRequest, SceneSettings, SegmentationDimensionality, SegmentationModelRevision,
    SegmentationPromptCapability, SegmentationTaskKind, SelectedLabel3dRequest, SourceChunkScalar,
    SourcePlaneChunksRequest, TileDisplayRecipe, TrainSamDecoderJobPayload, UploadCreateRequest,
    UploadSessionSummary, VolumeRenderIntent, MAX_SAM_MASK_PATCH_BYTES,
    SAM_MASK_PATCH_CONTENT_TYPE, SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
use newvolim_residency::points::MarkerSet;
use newvolim_scene::{qupath::Annotation as QuPathAnnotation, qupath_geojson, LayerId};
#[cfg(test)]
use palace_frame::render_local_zarr_orthogonal_at_png;
use palace_frame::{
    render_local_zarr_with_camera_attachments, CameraControls, FrameSize, NativeMaskVolume,
    NativeProjectedMarker, PersistentFrameRenderer, PersistentRefineResult, PersistentRenderResult,
    ProgressiveFramePolicy, ScalarPlacement, ScalarRenderMode, ScalarTransfer,
    ScalarVolumeSelection, ScalarVolumeSource,
};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot};
use tokio_util::io::ReaderStream;
use tower_http::{
    compression::{CompressionLayer, CompressionLevel},
    cors::CorsLayer,
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
};

/// Bounds a single unauthenticated loopback frame request before it reaches the renderer.
const MAX_FRAME_PIXELS: u64 = newvolim_protocol::MAX_VOLUME_FRAME_PIXELS;

static MOVIE_THUMBNAIL_RENDER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SCIENTIFIC_SESSION_STORE: OnceLock<SessionStore> = OnceLock::new();

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Loopback-only default. Do not expose this service beyond a trusted boundary without an
    /// authentication, tenancy, audit, and remote-source policy.
    #[arg(long, default_value = "127.0.0.1:9876")]
    bind: SocketAddr,

    /// CPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_usize)]
    palace_cpu_cache_bytes: usize,

    /// GPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_u64)]
    palace_gpu_cache_bytes: u64,

    /// Maximum number of Palace dataset operator graphs retained by the render worker.
    #[arg(long, default_value_t = 32)]
    palace_cached_datasets: usize,

    /// Palace Vulkan device index used by the persistent render worker. Repeat or provide a
    /// comma-separated list to admit several devices; one device avoids unused per-device caches.
    #[arg(long, value_delimiter = ',', default_value = "0")]
    palace_device: Vec<usize>,

    /// A filesystem root that clients may request datasets below. Repeat for multiple roots.
    #[arg(long)]
    allow_root: Vec<PathBuf>,

    /// Named Zarr dataset made available to frame and browser chunk clients as `name`. The path
    /// must be contained by an `--allow-root`. Repeat for multiple datasets.
    #[arg(long, value_name = "NAME=PATH")]
    dataset: Vec<String>,

    /// Recursively discover OME-Zarr image groups below this directory. The directory must be
    /// contained by an `--allow-root`. Repeat to scan multiple directory trees.
    #[arg(long, value_name = "DIR")]
    dataset_dir: Vec<PathBuf>,

    /// Named local catalog source. The directory is scanned recursively like `--dataset-dir`,
    /// while the stable ID and display name identify its tab in the browser. Repeat as needed.
    #[arg(long, value_name = "ID=DIR")]
    catalog_source: Vec<String>,

    /// Recursively discover `*.rozt-analysis/collection.json` artifacts below this directory.
    /// Repeat for multiple shared or project-specific analysis roots. When omitted, dataset and
    /// job-output roots are scanned for collections as well.
    #[arg(long, value_name = "DIR")]
    analysis_root: Vec<PathBuf>,

    /// Explicit browser origins allowed to read configured chunk datasets. Omit for same-origin
    /// use; wildcard CORS is never enabled by this service.
    #[arg(long)]
    cors_origin: Vec<HeaderValue>,

    /// Directory holding the built web page (the Trunk `dist/` of `newvolim-ui`). When given,
    /// the page is served at `/` from the same origin as the API, so a browser needs one port
    /// and no `--cors-origin`. API routes take precedence over files.
    #[arg(long, value_name = "DIR")]
    page_dir: Option<PathBuf>,

    /// Writable location for review overlays. Defaults to the platform user state directory,
    /// allowing source datasets to remain read-only.
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    /// Durable job manifests, logs, and progress. Jobs remain here until explicitly cleared.
    #[arg(long, value_name = "DIR")]
    job_dir: Option<PathBuf>,

    /// Named server-controlled root for separate job outputs. Repeat as ID=DIR. The directory
    /// must be under an --allow-root and is included in dataset discovery.
    #[arg(long, value_name = "ID=DIR")]
    job_output_root: Vec<String>,

    /// Permit configured job-output paths to traverse pre-existing symbolic links. This trusts
    /// the entire linked target hierarchy, including replacement of entries by other writers.
    /// Disabled by default so browser-submitted paths remain beneath the selected physical root.
    #[arg(long)]
    allow_job_output_symlinks: bool,

    /// Fixed local compute-profile memory ceiling passed to jobs and cache planners.
    #[arg(long, default_value_t = 8 * 1024 * 1024 * 1024_u64)]
    job_max_memory_per_node: u64,

    /// CPU count recorded in the fixed local compute profile and exposed to job planners.
    #[arg(long, default_value_t = 1)]
    job_cpus_per_node: u32,

    /// GPU count reserved by the fixed local compute profile.
    #[arg(long, default_value_t = 0)]
    job_gpus_per_node: u32,

    /// Optional GPU kind recorded in job provenance.
    #[arg(long)]
    job_gpu_kind: Option<String>,

    /// Fixed wall-time ceiling in seconds recorded in every job manifest.
    #[arg(long, default_value_t = 86_400)]
    job_wall_time_seconds: u64,

    /// Fixed scratch-space allowance recorded in every job manifest.
    #[arg(long, default_value_t = 0)]
    job_scratch_bytes: u64,

    /// Maximum number of local job processes admitted at once.
    #[arg(long, default_value_t = 2)]
    job_local_concurrency: usize,

    /// Total memory available to concurrently running local jobs. Defaults to the per-job ceiling
    /// multiplied by --job-local-concurrency.
    #[arg(long)]
    job_local_total_memory: Option<u64>,

    /// Total GPUs available for ownership admission by local jobs. Defaults to
    /// --job-gpus-per-node.
    #[arg(long)]
    job_local_gpu_capacity: Option<u32>,

    /// Execute non-embedded batch jobs locally or submit them to a configured SLURM cluster.
    #[arg(long, value_enum, default_value_t = JobBackendChoice::LocalProcess)]
    job_backend: JobBackendChoice,

    #[arg(long, value_name = "FILE")]
    slurm_runner: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_sbatch: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_squeue: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_sacct: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_scancel: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_scontrol: Option<PathBuf>,
    #[arg(long)]
    slurm_cluster: Option<String>,
    #[arg(long)]
    slurm_partition: Option<String>,
    #[arg(long)]
    slurm_account: Option<String>,
    #[arg(long)]
    slurm_qos: Option<String>,
    #[arg(long, value_name = "FILE")]
    slurm_script_preamble: Option<PathBuf>,
    #[arg(long, default_value_t = 2_000)]
    slurm_poll_interval_ms: u64,

    /// Require login for API and WebSocket access. Authentication is disabled by default.
    #[arg(long, value_enum, default_value_t = AuthMode::Off)]
    auth: AuthMode,

    /// SQLite user/session database. Also used by the `users` administration commands.
    #[arg(long, value_name = "FILE")]
    auth_db: Option<PathBuf>,

    /// Mark the session cookie Secure. Enable when ROZT is served over HTTPS.
    #[arg(long)]
    secure_cookie: bool,

    #[arg(long, default_value_t = 24)]
    session_lifetime_hours: u64,

    /// SAM2.1 Hiera Tiny checkpoint. When omitted, the inspectable development predictor is used.
    #[arg(long, value_name = "FILE")]
    sam_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Small checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_small_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Base+ checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_base_plus_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Large checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_large_checkpoint: Option<PathBuf>,

    /// Native SAM1 ViT-B or micro-sam ViT-B checkpoint (`.safetensors` or PyTorch `.pt`).
    #[arg(long, value_name = "FILE")]
    sam1_checkpoint: Option<PathBuf>,

    /// Configured Cellpose OME-Zarr executable; requires --cellpose-model.
    #[arg(long, value_name = "FILE", requires = "cellpose_model")]
    cellpose_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "cellpose_job_executable")]
    cellpose_model: Option<PathBuf>,

    /// Configured StarDist OME-Zarr executable; requires --stardist-model.
    #[arg(long, value_name = "FILE", requires = "stardist_model")]
    stardist_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "DIR", requires = "stardist_job_executable")]
    stardist_model: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "stardist_job_executable")]
    stardist_weights: Option<PathBuf>,

    /// Teresa registration executable used by the register-and-merge batch job.
    #[arg(long, value_name = "FILE")]
    registration_job_executable: Option<PathBuf>,

    /// Fixed release executable for bead-to-epithelium analysis jobs.
    #[arg(long, value_name = "FILE")]
    bead_job_executable: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum AuthMode {
    Off,
    Required,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum JobBackendChoice {
    LocalProcess,
    Slurm,
}

#[derive(Subcommand)]
enum Command {
    Users {
        #[command(subcommand)]
        command: UserCommand,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    Add {
        username: String,
        #[arg(long)]
        password_stdin: bool,
        /// The account may view data but not change it or run jobs.
        #[arg(long)]
        readonly: bool,
    },
    /// Make an account read-only, or with `--off` lift it.
    Readonly {
        username: String,
        #[arg(long)]
        off: bool,
    },
    /// The passwordless guest account the login page offers.
    Guest {
        #[command(subcommand)]
        command: GuestCommand,
    },
    SetPassword {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    Disable {
        username: String,
    },
    List,
}

#[derive(Subcommand)]
enum GuestCommand {
    /// Offer passwordless guest access (read-only unless `--writable`).
    Enable {
        #[arg(long)]
        writable: bool,
    },
    /// Stop offering guest access and end guest sessions.
    Disable,
}

fn sam2_revision(
    path: &Path,
    variant: Sam2Variant,
    digests: &mut CheckpointDigestCache,
) -> Result<SegmentationModelRevision, String> {
    let revision_id = digests.revision_id(path, "SAM2")?;
    let (suffix, display_name, family) = match variant {
        Sam2Variant::HieraTiny => ("tiny", "SAM 2.1 Hiera Tiny", "sam2.1-hiera"),
        Sam2Variant::HieraSmall => ("small", "SAM 2.1 Hiera Small", "sam2.1-hiera-small"),
        Sam2Variant::HieraBasePlus => {
            ("base-plus", "SAM 2.1 Hiera Base+", "sam2.1-hiera-base-plus")
        }
        Sam2Variant::HieraLarge => ("large", "SAM 2.1 Hiera Large", "sam2.1-hiera-large"),
    };
    Ok(SegmentationModelRevision {
        model_id: format!("sam2.1-hiera-{suffix}"),
        revision_id,
        display_name: display_name.into(),
        family: family.into(),
        runtime_id: "blockflow-sam2-rs-v1".into(),
        tasks: vec![
            SegmentationTaskKind::InteractiveBinaryInstance,
            SegmentationTaskKind::AutomaticInstance,
        ],
        prompts: vec![
            SegmentationPromptCapability::PositivePoints,
            SegmentationPromptCapability::NegativePoints,
            SegmentationPromptCapability::Boxes,
            SegmentationPromptCapability::DenseMask,
            SegmentationPromptCapability::PriorLogits,
        ],
        dimensionality: vec![
            SegmentationDimensionality::TwoD,
            SegmentationDimensionality::OrderedSequence,
        ],
        interactive_planes: vec![
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ],
        training_scopes: vec![ModelTrainingScope::MaskDecoder],
        label_schema: None,
        pretrained: true,
        archived: false,
        deployment_aliases: Vec::new(),
        evaluation: None,
    })
}

fn sam1_vit_b_revision(
    path: &Path,
    digests: &mut CheckpointDigestCache,
) -> Result<SegmentationModelRevision, String> {
    let revision_id = digests.revision_id(path, "SAM1")?;
    let file_name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (model_id, display_name) = if file_name.contains("em_organelles") {
        (
            "microsam-vit-b-em-organelles",
            "microSAM ViT-B EM Organelles",
        )
    } else if file_name.contains("_lm") {
        ("microsam-vit-b-lm", "microSAM ViT-B Light Microscopy")
    } else {
        ("sam1-vit-b", "SAM1 ViT-B")
    };
    Ok(SegmentationModelRevision {
        model_id: model_id.into(),
        revision_id,
        display_name: display_name.into(),
        family: "sam1-vit".into(),
        runtime_id: "blockflow-sam1-candle-v1".into(),
        tasks: vec![SegmentationTaskKind::InteractiveBinaryInstance],
        prompts: vec![
            SegmentationPromptCapability::PositivePoints,
            SegmentationPromptCapability::NegativePoints,
            SegmentationPromptCapability::Boxes,
            SegmentationPromptCapability::DenseMask,
            SegmentationPromptCapability::PriorLogits,
        ],
        dimensionality: vec![SegmentationDimensionality::TwoD],
        interactive_planes: vec![
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ],
        training_scopes: vec![ModelTrainingScope::MaskDecoder],
        label_schema: None,
        pretrained: true,
        archived: false,
        deployment_aliases: Vec::new(),
        evaluation: None,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedCheckpointDigest {
    bytes: u64,
    modified_ns: u128,
    revision_id: String,
}

mod checkpoint_digest_cache;
use checkpoint_digest_cache::CheckpointDigestCache;

#[derive(Clone)]
struct AppState {
    /// One immutable catalog generation. Image roots, feature roots, browser entries and plates
    /// are never installed independently, so a request cannot observe a mixed publication.
    catalog: Arc<RwLock<Arc<LiveCatalogSnapshot>>>,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    /// One portable-renderer session per configured dataset, opened on first use. It is the
    /// same `LocalSession` the desktop runs, so a frame served here is the frame the desktop
    /// would display, rendered by the same route, and channel edits sent to it persist across
    /// requests from every client of that dataset.
    sessions: SessionStore,
    annotations: AnnotationStore,
    features: FeatureStore,
    jobs: JobStore,
    uploads: UploadStore,
    auth: AuthStore,
    /// Browser-safe immutable model revisions. Checkpoint paths remain private to the server.
    model_catalog: ModelCatalog,
    sam: Option<SamWorker>,
    sam_masks: SamMaskStore,
    annotation_snapshots: AnnotationSnapshotStore,
    movies: MovieStore,
    views: ViewStore,
    /// Palace tasks are not yet cancellable. The dispatcher retains one active task and only
    /// the newest waiting request, preventing an unbounded stale-render backlog.
    render_queue: mpsc::Sender<RenderDispatchCommand>,
    next_session_id: Arc<AtomicU64>,
}

#[derive(Clone, Default)]
struct RegistryConfig {
    explicit: Vec<String>,
    directories: Vec<PathBuf>,
    output_roots: Vec<JobOutputRoot>,
    sources: Vec<CatalogSourceConfig>,
    analysis_roots: Vec<PathBuf>,
    collections: CollectionCatalog,
    catalog_index: CatalogIndex,
    policy: LocalSourcePolicy,
}

#[derive(Clone, Debug, Default)]
struct LiveCatalogSnapshot {
    identity: CatalogIdentityIndex,
    datasets: HashMap<String, PathBuf>,
    overlays: HashMap<String, PathBuf>,
    /// Metadata/publication identity observed when this generation was installed. Controlled
    /// publications still bump the monotonic dataset version even when this digest is unchanged.
    fingerprints: HashMap<String, String>,
    entries: Vec<DatasetListEntry>,
    plates: PlateCatalog,
    /// Collection manifests belong to the same immutable generation as datasets and metadata.
    /// A rescan constructs a detached catalogue and installs both owners in one pointer swap.
    collections: CollectionCatalog,
    revision: u64,
}

mod catalog_identity_index;
use catalog_identity_index::CatalogIdentityIndex;
mod filesystem_capability;

#[derive(Clone, Debug)]
struct CatalogSourceConfig {
    id: String,
    display_name: String,
    root: Option<PathBuf>,
    writable: bool,
}

mod catalog_scan_coordinator;
use catalog_scan_coordinator::CatalogScanCoordinator;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedCatalogSnapshot {
    /// Durable canonical identity records. The path maps below remain a backward-compatible
    /// locator representation for snapshots written before stable IDs existed.
    #[serde(default)]
    identity_records: Vec<PersistedDatasetIdentity>,
    datasets: BTreeMap<String, String>,
    #[serde(default)]
    overlays: BTreeMap<String, String>,
    #[serde(default)]
    entries: Vec<DatasetListEntry>,
    #[serde(default)]
    plates: PlateCatalog,
    #[serde(default)]
    collection_manifests: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedDatasetIdentity {
    id: newvolim_protocol::CanonicalDatasetId,
    legacy_name: String,
    image_path: String,
    feature_path: String,
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

impl AppState {
    fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, CanonicalApiError> {
        self.catalog
            .read()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog snapshot lock failed".into(),
                )
            })
    }

    fn install_catalog(&self, mut snapshot: LiveCatalogSnapshot) -> Result<(), CanonicalApiError> {
        snapshot.identity = CatalogIdentityIndex::build(&snapshot.datasets, &snapshot.overlays)
            .map_err(|message| {
                CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
            })?;
        *self.catalog.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog snapshot lock failed".into(),
            )
        })? = Arc::new(snapshot);
        Ok(())
    }

    fn collection_catalog(&self) -> Result<CollectionCatalog, CanonicalApiError> {
        self.catalog_snapshot()
            .map(|snapshot| snapshot.collections.clone())
    }

    fn resolve_canonical_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(newvolim_protocol::CanonicalDatasetId, String, PathBuf), CanonicalApiError> {
        let locator = locator.as_ref();
        let snapshot = self.catalog_snapshot()?;
        let qualified = locator
            .split_once("::")
            .and_then(|(source_id, dataset_id)| {
                let id = newvolim_protocol::CanonicalDatasetId::new(dataset_id.to_owned()).ok()?;
                snapshot
                    .entries
                    .iter()
                    .any(|entry| {
                        entry.source_id == source_id
                            && snapshot.identity.legacy_routes.get(&entry.name) == Some(&id)
                    })
                    .then_some(id)
            });
        let id = qualified
            .or_else(|| snapshot.identity.legacy_routes.get(locator).cloned())
            .or_else(|| {
                newvolim_protocol::CanonicalDatasetId::new(locator.to_owned())
                    .ok()
                    .filter(|id| snapshot.identity.by_id.contains_key(id))
            });
        let Some(id) = id else {
            return Err(CanonicalApiError::new(
                StatusCode::NOT_FOUND,
                "unknown configured dataset identity or legacy name".into(),
            ));
        };
        if let Some((legacy_name, image_root, _)) = snapshot.identity.by_id.get(&id) {
            return Ok((id, legacy_name.clone(), image_root.clone()));
        }
        Err(CanonicalApiError::from((
            StatusCode::NOT_FOUND,
            "unknown configured dataset identity or legacy name".into(),
        )))
    }

    /// Compatibility adapter for job payloads whose historical `DatasetId` field is a resolver
    /// input on admission and a canonical string after pinning. New cache/publication code must
    /// call `resolve_canonical_dataset_record` and retain the distinct canonical type.
    fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(DatasetId, String, PathBuf), CanonicalApiError> {
        self.resolve_canonical_dataset_record(locator)
            .map(|(id, name, root)| (DatasetId::from(id.as_str()), name, root))
    }

    fn resolve_dataset(&self, name: impl AsRef<str>) -> Result<PathBuf, CanonicalApiError> {
        self.resolve_canonical_dataset_record(name)
            .map(|(_, _, root)| root)
    }

    /// The root a dataset's labels, tables and review state live under: an overlay dataset's
    /// own root, otherwise the image root.
    fn resolve_features(&self, name: impl AsRef<str>) -> Result<PathBuf, CanonicalApiError> {
        let snapshot = self.catalog_snapshot()?;
        let (id, _, _) = self.resolve_canonical_dataset_record(name)?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, _, feature_root)| feature_root.clone())
            .ok_or_else(|| {
                CanonicalApiError::new(StatusCode::NOT_FOUND, "unknown dataset identity".into())
            })
    }

    fn dataset_list(&self) -> Result<DatasetList, CanonicalApiError> {
        let snapshot = self.catalog_snapshot()?;
        let mut entries = snapshot.entries.clone();
        let entry_by_name = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.clone()))
            .collect::<HashMap<_, _>>();
        let mut records = BTreeMap::<newvolim_protocol::CanonicalDatasetId, DatasetRecord>::new();
        for entry in &mut entries {
            let Some(id) = snapshot.identity.legacy_routes.get(&entry.name).cloned() else {
                continue;
            };
            entry.dataset_id = id.clone();
            let feature_entry = entry
                .overlays
                .iter()
                .find_map(|name| entry_by_name.get(name))
                .unwrap_or(entry);
            let version = self
                .sessions
                .dataset_versions
                .version(id.as_str())
                .map_err(|message| {
                    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message)
                })?
                .try_into()
                .map_err(|message: &'static str| {
                    (StatusCode::INTERNAL_SERVER_ERROR, message.to_owned())
                })?;
            let record = records.entry(id.clone()).or_insert_with(|| DatasetRecord {
                id: id.clone(),
                source_id: entry.source_id.clone(),
                logical_path: entry.path.clone(),
                image_locator: DatasetLocator {
                    source_id: entry.source_id.clone(),
                    logical_path: entry.path.clone(),
                },
                feature_locator: DatasetLocator {
                    source_id: feature_entry.source_id.clone(),
                    logical_path: feature_entry.path.clone(),
                },
                kind: if entry.overlay_of.is_some() {
                    DatasetKind::Overlay
                } else {
                    DatasetKind::Image
                },
                publication_version: version,
                fingerprint: snapshot
                    .fingerprints
                    .get(&entry.name)
                    .cloned()
                    .unwrap_or_default(),
                legacy_names: Vec::new(),
            });
            if !record.legacy_names.contains(&entry.name) {
                record.legacy_names.push(entry.name.clone());
                record.legacy_names.sort();
            }
        }
        let plates = snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect();
        Ok(DatasetList {
            records: records.into_values().collect(),
            legacy_datasets: Vec::new(),
            sources: self
                .registry_config
                .sources
                .iter()
                .map(|source| CatalogSource {
                    id: source.id.clone(),
                    display_name: source.display_name.clone(),
                    kind: CatalogSourceKind::Local,
                    capabilities: CatalogSourceCapabilities {
                        refresh: true,
                        write_metadata: source.writable,
                        organize: source.writable && source.root.is_some(),
                    },
                    error: None,
                })
                .collect(),
            metadata_keys: metadata_key_summaries(&entries),
            entries,
            plates,
            catalog_revision: snapshot.revision,
            scan: self.catalog_scan.status(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
/// Scheduler ownership identity. The variant is part of equality, so a socket counter can never
/// alias a server-issued view UUID even if their numeric representations happen to match.
enum SessionId {
    Socket(u64),
    View(
        u128,
        newvolim_protocol::RenderClientId,
        newvolim_protocol::RenderStreamId,
    ),
}

mod session_store;
use session_store::SessionStore;

// A tab gets its own mutable recipe. Native readers/chunk caches remain shared.
tokio::task_local! { static REQUEST_VIEW_SCOPE: Option<newvolim_protocol::ViewSessionId>; }
fn current_view_scope() -> Option<newvolim_protocol::ViewSessionId> {
    REQUEST_VIEW_SCOPE.try_with(Clone::clone).ok().flatten()
}

fn published_scientific_session(dataset: &str, root: &Path) -> Result<LocalSession, String> {
    SCIENTIFIC_SESSION_STORE
        .get_or_init(SessionStore::default)
        .session_for(dataset, root)
}

pub(crate) fn published_scientific_revision(dataset: &str, root: &Path) -> Result<String, String> {
    SCIENTIFIC_SESSION_STORE
        .get_or_init(SessionStore::default)
        .revision_for(dataset, root)
}

pub(crate) fn published_scientific_source_identity(
    dataset: &str,
    root: &Path,
) -> Result<(String, newvolim_protocol::PinnedDatasetVersion, String), String> {
    let store = SCIENTIFIC_SESSION_STORE.get_or_init(SessionStore::default);
    let stable = dataset_identity::stable_dataset_id(root)?;
    let (publication, revision) = store.source_authority(dataset, root)?;
    Ok((stable.as_str().to_owned(), publication, revision))
}
fn scoped_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let scope = current_view_scope();
    tokio::task::spawn_blocking(move || REQUEST_VIEW_SCOPE.sync_scope(scope, work))
}

/// Admit synchronous durability work before it reaches Tokio's blocking pool. `spawn_blocking`
/// alone has an unbounded queue, so public upload/job requests must use this bounded front door.
async fn bounded_storage<F, R>(work: F) -> Result<R, String>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    static STORAGE_SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let permit = STORAGE_SLOTS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(8)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| "storage operation capacity is full; retry shortly".to_owned())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| "storage operation worker stopped".to_owned())
}
async fn isolate_view_recipe(
    State(auth): State<AuthStore>,
    request: Request<Body>,
    next: middleware::Next,
) -> Response {
    let bootstrap_route =
        request.uri().path() == "/health" || request.uri().path().starts_with("/v1/auth/");
    let query_scope = request.uri().query().and_then(|query| {
        serde_urlencoded::from_str::<HashMap<String, String>>(query)
            .ok()
            .and_then(|mut fields| fields.remove("viewScope"))
    });
    let scope = request
        .headers()
        .get("x-rozt-view")
        .and_then(|h| h.to_str().ok())
        .filter(|scope| !scope.is_empty())
        .map(str::to_owned)
        .or(query_scope);
    let scope = match scope.filter(|_| !bootstrap_route) {
        Some(scope) => match auth.validate_view_session(&scope) {
            Ok(scope) => Some(scope),
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        },
        None => None,
    };
    REQUEST_VIEW_SCOPE.scope(scope, next.run(request)).await
}

struct FrameJob {
    admitted_at: Instant,
    /// Monotonic camera generation assigned by the client before concurrent scene preparation.
    /// Dispatcher ordering must use this value, never task/channel arrival order.
    request_generation: u64,
    session_prepare_ms: f64,
    captured_session: Option<LocalSession>,
    /// Owned read authority shared with batch writers; lives until the renderer has completed and
    /// packaged this frame, even if the initiating socket task is cancelled.
    _dataset_read_leases: Vec<job_store::DatasetLeaseGuard>,
    /// Socket scene state is prepared once per immutable scene revision. Camera-only requests
    /// share this cell, so annotation binding, marker extraction and instance placement never
    /// run in the high-frequency camera path.
    prepared_scene: Option<Arc<std::sync::OnceLock<PreparedScientificScene>>>,
    session_id: SessionId,
    sessions: SessionStore,
    annotations: AnnotationStore,
    annotation_roots: HashMap<String, PathBuf>,
    features: FeatureStore,
    object_overlays: Vec<ObjectOverlayRequest>,
    selected_label_overlays: Vec<SelectedLabel3dRequest>,
    instance_overlays: Vec<newvolim_protocol::ImageInstanceOverlays>,
    movie_scene: Option<newvolim_protocol::SceneSnapshot>,
    root: PathBuf,
    /// Where the overlays' tables live: `root`, or an overlay dataset's own root.
    feature_root: PathBuf,
    size: FrameSize,
    controls: CameraControls,
    render_work: VolumeRenderWork,
    wants_depth: bool,
    lossy_interactive: bool,
    view: RenderView,
    #[cfg(test)]
    crosshair: Option<[u32; 3]>,
    #[cfg(test)]
    slice_zooms: [f64; 3],
    response: oneshot::Sender<RenderResult>,
}

enum RenderDispatchCommand {
    Render(FrameJob),
    /// Drop a superseded job before it acquires the serialized GPU stage. Active Palace work is
    /// intentionally allowed to finish, but its abandoned response can never be presented.
    CancelPending(SessionId),
    Close(SessionId),
}

#[derive(Clone)]
pub(crate) struct PreparedScientificScene {
    pub(crate) session: Option<LocalSession>,
    pub(crate) markers: Arc<MarkerSet>,
}

#[derive(Clone)]
struct InstalledVolumeScene {
    scene: newvolim_protocol::VolumeScene,
    /// Only successful preparation is memoized. Transient IO/GPU failures leave this cell empty
    /// so the next camera request can recover without reinstalling an otherwise valid scene.
    prepared: Arc<std::sync::OnceLock<PreparedScientificScene>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VolumeRenderWork {
    Present(VolumeRenderIntent),
    Refine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VolumeImageCodec {
    Png,
    LosslessWebp,
    LossyWebp,
}

impl VolumeImageCodec {
    const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::LosslessWebp | Self::LossyWebp => "image/webp",
        }
    }

    const fn wire_codec(self) -> FrameCodec {
        match self {
            Self::Png => FrameCodec::Png,
            Self::LosslessWebp => FrameCodec::LosslessWebp,
            Self::LossyWebp => FrameCodec::LossyWebp,
        }
    }
}

struct RenderedFrame {
    png: Vec<u8>,
    mime_type: &'static str,
    codec: FrameCodec,
    ray_distance_pfm: Option<Vec<u8>>,
    render_ms: f64,
    /// Detection markers drawn and the objects their overlays matched (before decimation).
    objects_shown: u64,
    objects_total: u64,
    /// Which route produced the frame, for the `Server-Timing` header and the socket reply.
    renderer: &'static str,
    /// Palace may return a usable preview while its residency loop is still refining.
    progress: &'static str,
    prepare_ms: f64,
    annotation_projection_ms: f64,
    native_timings: Option<palace_frame::PersistentRenderTimings>,
    portable_gpu_ms: f64,
    attachment_ms: f64,
    overlay_ms: f64,
    encode_ms: f64,
    queue_ms: f64,
    session_prepare_ms: f64,
    cache: RenderCacheTelemetry,
    portable_phases: PortablePhaseTelemetry,
}

#[derive(Clone, Copy, Debug, Default)]
struct RenderCacheTelemetry {
    chunk_hits: u64,
    chunk_misses: u64,
    page_hits: u64,
    page_misses: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PortablePhaseTelemetry {
    pack_ms: f64,
    prepare_ms: f64,
    submit_wait_ms: f64,
    decode_ms: f64,
    passes: u64,
}

struct VolumeRenderFrame {
    png: Vec<u8>,
    mime_type: &'static str,
    codec: VolumeImageCodec,
    ray_distance_pfm: Option<Vec<u8>>,
    renderer: &'static str,
    native_timings: Option<palace_frame::PersistentRenderTimings>,
    portable_gpu_ms: f64,
    attachment_ms: f64,
    overlay_ms: f64,
    encode_ms: f64,
    annotation_projection_ms: f64,
    cache: RenderCacheTelemetry,
    portable_phases: PortablePhaseTelemetry,
}

// Keep moving-camera work below one 60 Hz browser interval. At 10 ms Palace's render/resolve,
// scene preparation and WebP encoding together took about 19--23 ms: slow pointer movement was
// smooth, but input arriving every animation frame crossed the service-rate boundary and made
// the newest-only queue skip sharply. The settled request restores full convergence immediately
// after input stops, so spending fewer samples on a transient frame is the correct trade-off.
const PALACE_INTERACTIVE_BUDGET: Duration = Duration::from_millis(5);
// Settled work begins only after the camera debounce. A full convergence-sized slice avoids
// repeatedly rebuilding and submitting the same persistent Palace frame across refinements.
const PALACE_SETTLED_BUDGET: Duration = Duration::from_millis(50);
/// Palace's deadline bounds a convergence slice, not an individual Vulkan dispatch. Very short
/// slices repeat setup and can turn a two-pass refinement into many long, non-preemptible passes.
/// Responsiveness instead comes from the idle delay, low-priority admission, and latest-only
/// pending camera state; once refinement is admitted, give it enough time to converge efficiently.
const PALACE_REFINEMENT_BUDGET: Duration = Duration::from_millis(50);
/// Do not start background convergence immediately after the useful settled preview. This timer
/// is owned by the socket request and is aborted when a newer camera arrives.
const PALACE_REFINEMENT_IDLE: Duration = Duration::from_millis(120);
fn encode_portable_volume_transport(
    attachments: &palace_core::gpu::PortableFrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => {
            palace_png::encode_portable_for_transport(attachments, false)
                .into_parts()
                .0
        }
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
        )?,
        VolumeImageCodec::LossyWebp => palace_png::encode_rgba_webp_lossy_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
            78.0,
        )?,
    };
    let depth = if wants_depth {
        let depth = palace_png::RayDistanceFrame::new(
            attachments.width,
            attachments.height,
            attachments.first_opacity_distance.clone(),
        )
        .map_err(|error| error.to_string())?;
        Some(palace_png::encode_ray_distance_pfm(&depth))
    } else {
        None
    };
    Ok((image, depth))
}

fn encode_palace_volume_transport(
    attachments: &palace_png::FrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => palace_png::encode_rgba(attachments.color()),
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp(attachments.color())?,
        VolumeImageCodec::LossyWebp => palace_png::encode_rgba_webp_lossy_parts(
            attachments.color().width(),
            attachments.color().height(),
            attachments.color().pixels(),
            78.0,
        )?,
    };
    let depth = wants_depth
        .then(|| {
            attachments
                .ray_distance()
                .map(palace_png::encode_ray_distance_pfm)
        })
        .flatten();
    Ok((image, depth))
}

fn palace_native_scalar_request(
    session: &LocalSession,
) -> Option<(PathBuf, Vec<(ScalarVolumeSource, ScalarTransfer)>)> {
    let native = session.palace_native_scalar_channels()?;
    let root = native.first()?.root.clone();
    let channels = native
        .into_iter()
        .map(|native| {
            let rotation = native.placement.rotation_matrix();
            let placement = ScalarPlacement::new(std::array::from_fn(|palace_row| {
                let xyz_row = 2 - palace_row;
                std::array::from_fn(|column| {
                    if column < 3 {
                        rotation[xyz_row][2 - column] as f32
                    } else {
                        native.placement.translation_xyz[xyz_row] as f32
                    }
                })
            }))
            .ok()?;
            Some((
                ScalarVolumeSource {
                    root: native.root,
                    selection: ScalarVolumeSelection {
                        source_revision: native.source_revision,
                        source_index: native.source_index,
                        timepoint: native.timepoint,
                        channel_axis: native.channel_axis,
                        time_axis: native.time_axis,
                        spatial_axes_xyz: native.spatial_axes_xyz,
                    },
                },
                ScalarTransfer {
                    window: [
                        native.channel.window.start as f32,
                        native.channel.window.end as f32,
                    ],
                    color_srgb: native.channel.color_srgb,
                    opacity: native.channel.opacity,
                    inverted: native.channel.inverted,
                    opacity_reference_scale: native.opacity_reference_scale,
                    placement,
                    render_mode: match native.channel.volume_mode {
                        newvolim_scene::ChannelVolumeMode::Volume => ScalarRenderMode::Volume,
                        newvolim_scene::ChannelVolumeMode::Isosurface => {
                            ScalarRenderMode::Isosurface {
                                value: native.channel.isosurface_value,
                            }
                        }
                    },
                },
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((root, channels))
}

fn palace_native_masks(markers: &MarkerSet) -> Option<Vec<NativeMaskVolume>> {
    markers
        .masks
        .iter()
        .map(|mask| {
            if mask.cache_id == 0
                || mask.palette_indices.is_empty()
                || mask
                    .voxel_size_xyz
                    .iter()
                    .any(|value| !value.is_finite() || *value <= 0.0)
            {
                return None;
            }
            let rotation = mask.placement.rotation_matrix();
            // inverse rotation is the transpose. Input columns are scene Z,Y,X while output rows
            // are native voxel X,Y,Z, hence the explicit axis reversal.
            let scene_zyx_to_voxel_xyz = std::array::from_fn(|native_axis| {
                let inverse_row = std::array::from_fn::<_, 3, _>(|scene_xyz_axis| {
                    rotation[scene_xyz_axis][native_axis]
                });
                std::array::from_fn(|column| {
                    if column < 3 {
                        (inverse_row[2 - column] / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    } else {
                        (-inverse_row
                            .iter()
                            .zip(mask.placement.translation_xyz)
                            .map(|(coefficient, translation)| coefficient * translation)
                            .sum::<f64>()
                            / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    }
                })
            });
            let pack = |rgba: [u8; 4]| u32::from_le_bytes(rgba);
            Some(NativeMaskVolume {
                cache_id: mask.cache_id,
                dimensions_xyz: mask.dimensions_xyz,
                occupied_min_xyz: mask.occupied_min_xyz,
                occupied_max_xyz: mask.occupied_max_xyz,
                scene_zyx_to_voxel_xyz,
                palette_indices: mask.palette_indices.clone(),
                palette_rgba: mask
                    .palette
                    .iter()
                    .copied()
                    .map(pack)
                    .collect::<Vec<_>>()
                    .into(),
                default_rgba: pack(mask.rgba),
                shaded: mask.shaded,
                surface_only: mask.surface_only,
                exclude_volume_boundary: mask.exclude_volume_boundary,
            })
        })
        .collect()
}

fn palace_native_markers(
    markers: &MarkerSet,
    camera: &newvolim_residency::points::ProjectionCamera,
    size: FrameSize,
) -> Option<Vec<NativeProjectedMarker>> {
    if !markers.segments.is_empty() || markers.points.len() > 1_000_000 {
        return None;
    }
    Some(
        markers
            .points
            .iter()
            .filter_map(|point| {
                let projection = camera.project(point.position_zyx, size.width, size.height)?;
                let scale = camera.pixels_per_unit(projection.forward_distance, size.height);
                let radius = (point.radius_world.max(0.0) * scale)
                    .max(point.radius_pixels)
                    .clamp(
                        newvolim_residency::points::MIN_MARKER_RADIUS_PIXELS,
                        newvolim_residency::points::MAX_MARKER_RADIUS_PIXELS,
                    );
                (radius.is_finite() && scale.is_finite() && scale > 0.0).then_some(
                    NativeProjectedMarker {
                        center_pixel: projection.pixel,
                        center_distance: projection.ray_distance,
                        depth_radius: radius / scale,
                        radius_pixels: radius,
                        rgba: point.rgba,
                    },
                )
            })
            .collect(),
    )
}

/// The volume frame for one request. With the dataset's portable session available this is
/// `scene_route_frame` — the same function the desktop displays and picks against, in its own
/// order of preference (demand-driven, static Palace scene, native recorder) — with the
/// session's annotations composited over a Palace frame. Without a session (a dataset that
/// cannot be opened as a portable layer, or a route error) it is Palace's Vulkan raycaster,
/// which is what every server frame was before.
fn render_volume_frame(
    session: Option<&LocalSession>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    markers: &MarkerSet,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
) -> Result<VolumeRenderFrame, String> {
    if let Some(session) = session {
        let native_request = palace_native_scalar_request(session);
        let render_plan = scene_render_plan(
            session,
            markers,
            wants_depth,
            true,
            palace_native.is_some() && native_request.is_some(),
        );
        let semantics = render_plan.intent;
        #[cfg(not(feature = "overlay-scientific"))]
        if semantics.projected_annotations
            || semantics.world_annotations
            || semantics.marker_points
            || semantics.marker_segments
            || semantics.mask_volumes
        {
            return Err(
                "scientific overlay compositor is not installed in this server build".into(),
            );
        }
        let request = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        // Every image layer hidden: overlays over an empty frame of the same camera geometry.
        if let Some(empty_plan) = render_plan.attempt(RenderBackend::EmptyScene) {
            let mut executed_composition = ExecutedComposition::default();
            let composition = empty_plan.composition_for(&executed_composition);
            let attachments = composite_scene_overlays(
                session,
                request,
                empty_scene_frame(request)?,
                markers,
                true,
                false,
            )?;
            finish_composition(&composition, &mut executed_composition)
                .map_err(|error| format!("empty-scene composition contract failed: {error:?}"))?;
            stage.release();
            let (png, pfm) =
                encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
            return Ok(VolumeRenderFrame {
                png,
                mime_type: image_codec.mime_type(),
                codec: image_codec,
                ray_distance_pfm: pfm,
                renderer: "portable-empty",
                native_timings: None,
                portable_gpu_ms: 0.0,
                attachment_ms: 0.0,
                overlay_ms: 0.0,
                encode_ms: 0.0,
                annotation_projection_ms: 0.0,
                cache: Default::default(),
                portable_phases: Default::default(),
            });
        }
        // Prefer Palace's mature native Vulkan runtime when it can represent the scene exactly.
        // The capability check is deliberately narrow. One to four scalar volumes with matched
        // source pyramids may carry independent proper-rigid placements and are integrated in one
        // Palace ray march; a lone scalar may instead be an isosurface. Unsupported geometry
        // stays on the portable ordered-scene renderer rather than silently losing a layer.
        // Keep embedded trace graphs on the native path. Palace composites their projected
        // ribbon triangles against the volume's first-opacity depth attachment on the GPU.
        // The portable renderer can integrate those triangles as ray events, but making that
        // exact translucent ordering the default turned every graph-bearing dataset into a
        // multi-second CPU preparation path even when the graph was modest.
        #[cfg(feature = "renderer-native")]
        let native_admitted = render_plan.attempt(RenderBackend::PalaceNativeScene);
        #[cfg(not(feature = "renderer-native"))]
        let native_admitted: Option<&newvolim_render::planner::PlannedRender> = None;
        if let (Some(service), Some((native_root, transfers)), Some(plan)) =
            (palace_native, native_request, native_admitted)
        {
            let annotation_projection_started = Instant::now();
            let annotations = palace_annotation_primitives(session, root, size, controls)?;
            let world_annotations = session.world_graph_annotations().cloned();
            let projected_on_gpu = !annotations.is_empty();
            let world_on_gpu = world_annotations.is_some();
            let annotation_projection_ms =
                annotation_projection_started.elapsed().as_secs_f64() * 1_000.0;
            let marker_camera =
                newvolim_portable::routes::session_marker_camera(session, controls)?;
            let mixed_depth_overlays = !markers.masks.is_empty()
                && (!markers.points.is_empty() || !markers.segments.is_empty());
            let native_masks = if mixed_depth_overlays {
                Vec::new()
            } else {
                palace_native_masks(markers).unwrap_or_default()
            };
            let masks_on_gpu = native_masks.len() == markers.masks.len();
            // Points and masks each stay on the GPU independently. Their mixed three-fragment
            // path remains on the exact CPU compositor until Palace and the CPU ray caster share
            // one deterministic depth-order key at near-coincident surfaces. Trails likewise
            // retain the CPU fallback for translucent overlap ordering.
            let native_markers = if markers.masks.is_empty() {
                palace_native_markers(markers, &marker_camera, size)
            } else {
                None
            };
            let points_on_gpu = native_markers.is_some();
            let native_markers = native_markers.unwrap_or_default();
            let overlay_camera = if native_masks.is_empty() && world_annotations.is_none() {
                None
            } else {
                Some(palace_frame::CameraRayBasis {
                    origin: marker_camera.origin,
                    forward: marker_camera.forward,
                    right: marker_camera.right,
                    up: marker_camera.up,
                    focal_scale: marker_camera.focal_scale,
                })
            };
            let markers_need_depth = !markers.segments.is_empty()
                || (!points_on_gpu && !markers.points.is_empty())
                || (!masks_on_gpu && !markers.masks.is_empty());
            let read_depth = markers_need_depth || wants_depth;
            let frame_duration = match render_intent {
                VolumeRenderIntent::Interactive => PALACE_INTERACTIVE_BUDGET,
                VolumeRenderIntent::Settled | VolumeRenderIntent::Final => PALACE_SETTLED_BUDGET,
            };
            let palace_worker_started = Instant::now();
            let native_result = service.render(
                &native_root,
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                native_masks,
                native_markers,
                overlay_camera,
                ProgressiveFramePolicy {
                    frame_duration,
                    read_depth,
                },
            );
            let palace_worker_ms = palace_worker_started.elapsed().as_secs_f64() * 1_000.0;
            match native_result {
                Ok(native) => {
                    let mut executed_composition = ExecutedComposition::default();
                    if projected_on_gpu {
                        executed_composition.consumed(
                            CompositionSemantic::ProjectedAnnotations,
                            OverlayOwner::Backend,
                        );
                    }
                    if world_on_gpu {
                        executed_composition
                            .consumed(CompositionSemantic::WorldAnnotations, OverlayOwner::Backend);
                    }
                    if points_on_gpu && semantics.marker_points {
                        executed_composition
                            .consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
                    }
                    if masks_on_gpu && semantics.mask_volumes {
                        executed_composition
                            .consumed(CompositionSemantic::MaskVolumes, OverlayOwner::Backend);
                    }
                    let composition = plan.composition_for(&executed_composition);
                    // Palace has returned CPU-resident attachments and its dedicated Vulkan
                    // worker is free. Permit the next camera now; overlays and encoding below
                    // run concurrently on this blocking worker.
                    stage.release();
                    let native_timings = native.timings;
                    let renderer = if native.is_final() {
                        "palace-vulkan-final"
                    } else {
                        "palace-vulkan-preview"
                    };
                    let attachment_started = Instant::now();
                    if let Some(native) = native.attachments.portable_frame_attachments() {
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let overlay_started = Instant::now();
                        let mut cpu_markers = markers.clone();
                        if masks_on_gpu {
                            cpu_markers.masks.clear();
                        }
                        if points_on_gpu {
                            cpu_markers.points.clear();
                        }
                        let composite_annotations = !executed_composition
                            .is_consumed(CompositionSemantic::ProjectedAnnotations)
                            || !executed_composition
                                .is_consumed(CompositionSemantic::WorldAnnotations);
                        let attachments = composite_scene_overlays(
                            session,
                            request,
                            native,
                            &cpu_markers,
                            composite_annotations,
                            false,
                        )?;
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| format!("native composition contract failed: {error:?}"),
                        )?;
                        let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_portable_volume_transport(
                            &attachments,
                            wants_depth,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    if !read_depth {
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| {
                                format!("native backend omitted required composition: {error:?}")
                            },
                        )?;
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_palace_volume_transport(
                            &native.attachments,
                            false,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms: 0.0,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    eprintln!(
                        "Palace native route returned no depth attachment for {}",
                        root.display()
                    );
                }
                Err(error) => eprintln!(
                    "Palace native route declined {} after capability admission: {error}",
                    root.display()
                ),
            }
        } else if palace_native.is_some() {
            eprintln!(
                "Palace native route capability check declined {}",
                root.display()
            );
        }
        #[cfg(not(feature = "renderer-portable"))]
        return Err(
            "portable server renderer is not installed in this server build and the native route did not admit the scene"
                .into(),
        );
        let chunks_before = session.chunk_cache_stats();
        let pages_before = session.page_cache_stats();
        let portable_gpu_before = session.portable_gpu_total_ms();
        let portable_phases_before = session.portable_host_phase_totals();
        let portable_started = Instant::now();
        let portable_result = execute_portable_render_plan(session, request, markers, &render_plan);
        match portable_result {
            Ok((plan, executed_frame)) => {
                if executed_frame.execution.backend != plan.backend {
                    return Err(format!(
                        "renderer receipt backend {} differs from admitted {}",
                        executed_frame.execution.backend.name(),
                        plan.backend.name()
                    ));
                }
                let route = executed_frame.renderer;
                let mut executed_composition = executed_frame.backend_composition;
                let composition = plan.composition_for(&executed_composition);
                let route_ms = portable_started.elapsed().as_secs_f64() * 1_000.0;
                let portable_gpu_ms =
                    (session.portable_gpu_total_ms() - portable_gpu_before).max(0.0);
                let portable_phases_after = session.portable_host_phase_totals();
                let portable_phases = PortablePhaseTelemetry {
                    pack_ms: (portable_phases_after.pack_ms - portable_phases_before.pack_ms)
                        .max(0.0),
                    prepare_ms: (portable_phases_after.prepare_ms
                        - portable_phases_before.prepare_ms)
                        .max(0.0),
                    submit_wait_ms: (portable_phases_after.submit_wait_ms
                        - portable_phases_before.submit_wait_ms)
                        .max(0.0),
                    decode_ms: (portable_phases_after.decode_ms - portable_phases_before.decode_ms)
                        .max(0.0),
                    passes: portable_phases_after
                        .passes
                        .saturating_sub(portable_phases_before.passes),
                };
                let chunks_after = session.chunk_cache_stats();
                let pages_after = session.page_cache_stats();
                let cache = RenderCacheTelemetry {
                    chunk_hits: chunks_after.0.saturating_sub(chunks_before.0),
                    chunk_misses: chunks_after.1.saturating_sub(chunks_before.1),
                    page_hits: pages_after.0.saturating_sub(pages_before.0),
                    page_misses: pages_after.1.saturating_sub(pages_before.1),
                };
                let renderer = match route {
                    RouteRenderer::Demand => "portable-demand",
                    RouteRenderer::Palace => "portable-palace",
                    RouteRenderer::Native => "portable-native",
                };
                let overlay_started = Instant::now();
                let composite_annotations = !executed_composition
                    .is_consumed(CompositionSemantic::ProjectedAnnotations)
                    || !executed_composition.is_consumed(CompositionSemantic::WorldAnnotations);
                let attachments = composite_scene_overlays(
                    session,
                    request,
                    executed_frame.attachments,
                    markers,
                    composite_annotations,
                    executed_frame.physical_surfaces_are_integrated,
                )?;
                finish_composition(&composition, &mut executed_composition)
                    .map_err(|error| format!("portable composition contract failed: {error:?}"))?;
                stage.release();
                let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                let encode_started = Instant::now();
                let (png, pfm) =
                    encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
                let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                return Ok(VolumeRenderFrame {
                    png,
                    mime_type: image_codec.mime_type(),
                    codec: image_codec,
                    ray_distance_pfm: pfm,
                    renderer,
                    native_timings: None,
                    portable_gpu_ms,
                    attachment_ms: route_ms,
                    overlay_ms,
                    encode_ms,
                    annotation_projection_ms: 0.0,
                    cache,
                    portable_phases,
                });
            }
            // The store's chunks defeat every route, Vulkan included: report it, do not try.
            Err(portable_error)
                if is_unrenderable(&portable_error)
                    || newvolim_portable::comparison_slice::needs_common_frame(session) =>
            {
                return Err(portable_error);
            }
            Err(portable_error) => {
                // A root-only Vulkan retry cannot preserve the selected source channel, LUT,
                // transfer function, transforms or overlays. Returning the route failure is
                // preferable to a plausible-looking but scientifically different frame.
                return Err(format!(
                    "{portable_error} (no semantics-preserving fallback was admitted)"
                ));
            }
        }
    }
    let attachments = render_palace_native(palace_native, root, size, controls)?;
    stage.release();
    let (png, pfm) = encode_palace_volume_transport(&attachments, wants_depth, image_codec)?;
    Ok(VolumeRenderFrame {
        png,
        mime_type: image_codec.mime_type(),
        codec: image_codec,
        ray_distance_pfm: pfm,
        renderer: "vulkan",
        native_timings: None,
        portable_gpu_ms: 0.0,
        attachment_ms: 0.0,
        overlay_ms: 0.0,
        encode_ms: 0.0,
        annotation_projection_ms: 0.0,
        cache: Default::default(),
        portable_phases: Default::default(),
    })
}

fn render_palace_native(
    service: Option<&PalaceNativeService>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<palace_png::FrameAttachments, String> {
    match service {
        Some(service) => service
            .render(
                root,
                size,
                controls,
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                None,
                ProgressiveFramePolicy::default(),
            )
            .map(|result| result.attachments),
        None => render_local_zarr_with_camera_attachments(root, size, controls)
            .map_err(|error| error.to_string()),
    }
}

struct RenderedRefinement {
    render_ms: f64,
    renderer: &'static str,
    progress: &'static str,
    native_timings: palace_frame::PersistentRenderTimings,
    queue_ms: f64,
}

// Orthogonal movie/export work still uses the serialized render worker even though interactive
// panes use raw source chunks. Keep this internal result distinct from the removed legacy HTTP
// slice contract.
#[cfg(test)]
struct RenderedOrthogonal {
    png: [Vec<u8>; 3],
    render_ms: f64,
    voxel_shape_xyz: [u32; 3],
    crosshair_xyz: [u32; 3],
    viewport: bool,
}

enum RenderOutput {
    Volume(RenderedFrame),
    #[cfg(test)]
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

type RenderResult = Result<RenderOutput, String>;

struct RenderCompletion {
    dispatch_id: u64,
    response: oneshot::Sender<RenderResult>,
    result: RenderResult,
}

/// Signals that one job has finished all serialized GPU/Palace work. Its CPU overlay/encoding
/// tail may still be running, so the dispatcher can overlap that tail with the next GPU frame.
struct RenderStageRelease {
    dispatch_id: u64,
    sender: mpsc::UnboundedSender<u64>,
    released: bool,
}

impl RenderStageRelease {
    fn detached() -> Self {
        let (sender, _receiver) = mpsc::unbounded_channel();
        Self {
            dispatch_id: 0,
            sender,
            released: false,
        }
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.sender.send(self.dispatch_id);
        }
    }
}

impl Drop for RenderStageRelease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Maximum accepted control message. Frame bytes travel server-to-client and are separately
/// bounded by [`MAX_FRAME_PIXELS`]; this limits untrusted JSON before deserialization.
const MAX_SOCKET_REQUEST_BYTES: usize = 64 * 1024;

/// Hard upper bound for one metadata document or chunk served to browser clients. The direct
/// browser page pool is 4 MiB today, but metadata can be larger; callers must not turn this
/// local service into an unbounded file reader.
const MAX_ZARR_ASSET_BYTES: u64 = 16 * 1024 * 1024;

fn default_slice_axis() -> u32 {
    2
}

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let auth_db = args
        .auth_db
        .clone()
        .or_else(default_auth_db)
        .ok_or("no writable authentication database path")?;
    if let Some(command) = args.command {
        let auth = AuthStore::open(
            &auth_db,
            false,
            args.secure_cookie,
            args.session_lifetime_hours,
        )?;
        run_admin_command(&auth, command)?;
        return Ok(());
    }
    if args.allow_root.is_empty() {
        return Err("at least one --allow-root is required when serving ROZT".into());
    }
    let auth = AuthStore::open(
        &auth_db,
        args.auth == AuthMode::Required,
        args.secure_cookie,
        args.session_lifetime_hours,
    )?;
    if auth.required() && auth.enabled_user_count()? == 0 {
        eprintln!(
            "warning: login is required but {} has no enabled accounts, so nobody can sign in. \
             Add one with `newvolim-server --auth-db {} users add <name>` or offer guest access \
             with `users guest enable`.",
            auth_db.display(),
            auth_db.display()
        );
    }
    let (render_queue, queue_receiver) = mpsc::channel(8);
    tokio::spawn(render_dispatcher(
        queue_receiver,
        PalaceNativeConfig {
            cpu_cache_bytes: args.palace_cpu_cache_bytes,
            gpu_cache_bytes: args.palace_gpu_cache_bytes,
            cached_datasets: args.palace_cached_datasets,
            devices: args.palace_device,
        },
    ));
    let policy = LocalSourcePolicy::new(args.allow_root)?;
    let output_roots = parse_job_output_roots(
        &args.job_output_root,
        &policy,
        args.allow_job_output_symlinks,
    )?;
    let state_root = args.state_dir.clone().or_else(default_state_dir);
    let collection_catalog = CollectionCatalog::open(state_root.as_deref())?;
    let catalog_index = CatalogIndex::open(state_root.as_deref())?;
    let mut sources = parse_catalog_sources(&args.catalog_source, &args.dataset_dir, &policy)?;
    let dataset_directories = sources
        .iter()
        .filter_map(|source| source.root.clone())
        .collect::<Vec<_>>();
    let mut listing_roots = dataset_directories
        .iter()
        .map(|directory| policy.authorize(directory))
        .collect::<Result<Vec<_>, _>>()?;
    for output in &output_roots {
        if !listing_roots.contains(&output.path) {
            listing_roots.push(output.path.clone());
            sources.push(CatalogSourceConfig {
                id: unique_catalog_source_id(&output.id, &sources, &output.path),
                display_name: output.id.clone(),
                root: Some(output.path.clone()),
                writable: true,
            });
        }
    }
    if !args.dataset.is_empty() {
        sources.push(CatalogSourceConfig {
            id: unique_catalog_source_id("explicit", &sources, Path::new("explicit")),
            display_name: "Explicit datasets".to_owned(),
            root: None,
            writable: true,
        });
    }
    let analysis_roots = if args.analysis_root.is_empty() {
        output_roots.iter().map(|root| root.path.clone()).collect()
    } else {
        args.analysis_root
            .iter()
            .map(|root| policy.authorize(root))
            .collect::<Result<Vec<_>, _>>()?
    };
    let registry_config = RegistryConfig {
        explicit: args.dataset.clone(),
        directories: dataset_directories.clone(),
        output_roots: output_roots.clone(),
        sources: sources.clone(),
        analysis_roots,
        collections: collection_catalog,
        catalog_index: catalog_index.clone(),
        policy: policy.clone(),
    };
    // Bind the service without waiting for a recursive walk of every configured data root.
    // The rescan task below performs full dataset and overlay discovery off the async runtime
    // and atomically replaces these initial registries when it finishes.
    let mut datasets = if args.dataset.is_empty() {
        HashMap::new()
    } else {
        parse_dataset_registry(args.dataset, Vec::new(), &[], &policy)?
    };
    let mut overlays = HashMap::new();
    let mut catalog_revision = 0_u64;
    let mut persisted_entries = None;
    let mut persisted_manifests = Vec::new();
    let mut plate_catalog = PlateCatalog::default();
    match catalog_index.load_snapshot::<PersistedCatalogSnapshot>() {
        Ok(Some((revision, snapshot))) => match restore_persisted_catalog(snapshot, &policy) {
            Ok((cached_datasets, cached_overlays, entries, plates, manifests)) => {
                for (name, root) in cached_datasets {
                    datasets.entry(name).or_insert(root);
                }
                overlays = cached_overlays
                    .into_iter()
                    .filter(|(name, _)| datasets.contains_key(name))
                    .collect();
                if !entries.is_empty() {
                    persisted_entries = Some(entries);
                }
                persisted_manifests = manifests;
                catalog_revision = revision;
                plate_catalog = plates;
            }
            Err(message) => eprintln!("persistent catalog ignored: {message}"),
        },
        Ok(None) => {}
        Err(message) => eprintln!("persistent catalog ignored: {message}"),
    }
    if !persisted_manifests.is_empty() {
        if let Err(message) = registry_config
            .collections
            .replace_from_manifests(&persisted_manifests)
        {
            eprintln!("persistent collection catalog ignored: {message}");
        }
    }
    // Re-project the live registry on every start so catalog presentation fixes (such as 0.6
    // scene collapsing) apply immediately even when the filesystem snapshot predates them.
    // Expensive hydrated metadata is still reused by stable dataset ID.
    let persisted_metadata = persisted_entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.metadata.map(|metadata| (entry.name, metadata)))
        .collect::<HashMap<_, _>>();
    let mut dataset_entries = with_overlay_entries(
        dataset_list_entries(&datasets, &sources),
        &datasets,
        &overlays,
        &sources,
    );
    for entry in &mut dataset_entries {
        entry.metadata = persisted_metadata.get(&entry.name).cloned();
    }
    if catalog_revision == 0 {
        hydrate_dataset_metadata(&mut dataset_entries, &datasets, &catalog_index, false);
    }
    let maximum_memory = args.job_max_memory_per_node;
    let mut checkpoint_digests = CheckpointDigestCache::open(state_root.as_deref());
    let sam_checkpoint = args.sam_checkpoint.clone();
    let mut models = Vec::new();
    if let Some(checkpoint) = sam_checkpoint.as_ref() {
        models.push((
            sam2_revision(checkpoint, Sam2Variant::HieraTiny, &mut checkpoint_digests)?,
            checkpoint.clone(),
            BaseModelRuntime::Sam2(Sam2Variant::HieraTiny),
        ));
    }
    for (checkpoint, variant) in [
        (&args.sam2_small_checkpoint, Sam2Variant::HieraSmall),
        (&args.sam2_base_plus_checkpoint, Sam2Variant::HieraBasePlus),
        (&args.sam2_large_checkpoint, Sam2Variant::HieraLarge),
    ] {
        if let Some(checkpoint) = checkpoint {
            models.push((
                sam2_revision(checkpoint, variant, &mut checkpoint_digests)?,
                checkpoint.clone(),
                BaseModelRuntime::Sam2(variant),
            ));
        }
    }
    if let Some(checkpoint) = args.sam1_checkpoint.as_ref() {
        models.push((
            sam1_vit_b_revision(checkpoint, &mut checkpoint_digests)?,
            checkpoint.clone(),
            BaseModelRuntime::Sam1VitB,
        ));
    }
    let cellpose = args
        .cellpose_job_executable
        .clone()
        .zip(args.cellpose_model.clone())
        .map(|(executable, model)| ModelJobConfig {
            executable,
            model,
            weights: None,
        });
    let stardist = args
        .stardist_job_executable
        .clone()
        .zip(args.stardist_model.clone())
        .map(|(executable, model)| ModelJobConfig {
            executable,
            model,
            weights: args.stardist_weights.clone(),
        });
    let slurm = match args.job_backend {
        JobBackendChoice::LocalProcess => None,
        JobBackendChoice::Slurm => Some(SlurmBackendConfig {
            runner: args
                .slurm_runner
                .clone()
                .ok_or("--slurm-runner is required with --job-backend slurm")?,
            sbatch: args
                .slurm_sbatch
                .clone()
                .ok_or("--slurm-sbatch is required with --job-backend slurm")?,
            squeue: args
                .slurm_squeue
                .clone()
                .ok_or("--slurm-squeue is required with --job-backend slurm")?,
            sacct: args
                .slurm_sacct
                .clone()
                .ok_or("--slurm-sacct is required with --job-backend slurm")?,
            scancel: args
                .slurm_scancel
                .clone()
                .ok_or("--slurm-scancel is required with --job-backend slurm")?,
            scontrol: args
                .slurm_scontrol
                .clone()
                .ok_or("--slurm-scontrol is required with --job-backend slurm")?,
            cluster: args.slurm_cluster.clone(),
            partition: args.slurm_partition.clone(),
            account: args.slurm_account.clone(),
            qos: args.slurm_qos.clone(),
            script_preamble: args.slurm_script_preamble.clone(),
            poll_interval_ms: args.slurm_poll_interval_ms,
        }),
    };
    let jobs = JobStore::open(
        args.job_dir
            .or_else(default_job_dir)
            .ok_or("no writable job directory")?,
        maximum_memory,
        args.job_cpus_per_node,
        args.job_gpus_per_node,
        args.job_gpu_kind,
        args.job_wall_time_seconds,
        args.job_scratch_bytes,
        args.job_local_concurrency,
        args.job_local_total_memory.unwrap_or_else(|| {
            maximum_memory.saturating_mul(args.job_local_concurrency.max(1) as u64)
        }),
        args.job_local_gpu_capacity
            .unwrap_or(args.job_gpus_per_node),
        sam_checkpoint,
        args.sam2_small_checkpoint.clone(),
        args.sam2_base_plus_checkpoint.clone(),
        args.sam2_large_checkpoint.clone(),
        args.sam1_checkpoint.clone(),
        cellpose,
        stardist,
        args.registration_job_executable.clone(),
        args.bead_job_executable.clone(),
        slurm,
        output_roots,
    )?;
    let model_catalog = ModelCatalog::new(models, jobs.model_registry_root());
    let mut output_publications = jobs.publication_coordinator().subscribe();
    let pixel_cache_capacity = (maximum_memory / 4).min(512 * 1024 * 1024);
    let pixels = DatasetPixels::new(maximum_memory, pixel_cache_capacity);
    let sam_masks = match &state_root {
        Some(root) => SamMaskStore::open(root.join("sam-work-areas"))?,
        None => SamMaskStore::default(),
    };
    let annotation_snapshots = match &state_root {
        Some(root) => AnnotationSnapshotStore::open(root.join("annotation-snapshots"))?,
        None => AnnotationSnapshotStore::default(),
    };
    let movies = match &state_root {
        Some(root) => MovieStore::open(root.join("movies"))?,
        None => MovieStore::default(),
    };
    let views = match &state_root {
        Some(root) => ViewStore::open(root.join("views"))?,
        None => ViewStore::default(),
    };
    let uploads = UploadStore::open(
        state_root
            .as_ref()
            .map(|root| root.join("uploads"))
            .unwrap_or_else(|| PathBuf::from("/tmp/rozt-uploads")),
    )?;
    let dataset_versions = DatasetVersionStore::open(state_root.as_deref())?;
    let sessions = SessionStore::with_pixels(pixels)
        .with_dataset_versions(dataset_versions)
        .with_physical_state(
            state_root
                .as_ref()
                .map(|root| root.join("physical-objects")),
        );
    SCIENTIFIC_SESSION_STORE
        .set(sessions.clone())
        .map_err(|_| "scientific session store was initialized twice")?;
    if !sessions.prewarm_portable_renderer() {
        eprintln!("portable WGPU renderer unavailable; CPU fallback remains enabled");
    }
    let catalog_scan = CatalogScanCoordinator::default();
    catalog_scan.initialize(catalog_revision, datasets.len());
    let catalog_identity = CatalogIdentityIndex::build(&datasets, &overlays)?;
    let state = AppState {
        catalog: Arc::new(RwLock::new(Arc::new(LiveCatalogSnapshot {
            identity: catalog_identity,
            datasets,
            overlays,
            fingerprints: HashMap::new(),
            entries: dataset_entries,
            plates: plate_catalog,
            collections: registry_config.collections.clone(),
            revision: catalog_revision,
        }))),
        catalog_scan,
        registry_config,
        render_queue,
        next_session_id: Arc::new(AtomicU64::new(1)),
        annotations: AnnotationStore::with_session_authority(sessions.clone()),
        sessions,
        features: FeatureStore::with_state_root(state_root),
        jobs,
        uploads,
        auth,
        model_catalog,
        sam: args.sam_checkpoint.map(SamWorker::start),
        sam_masks,
        annotation_snapshots,
        movies,
        views,
    };
    for root in state
        .registry_config
        .sources
        .iter()
        .filter(|source| source.writable)
        .filter_map(|source| source.root.as_deref())
    {
        catalog_routes::recover_catalog_moves(root)?;
    }
    let evicting_sessions = state.sessions.clone();
    let invalidating_features = state.features.clone();
    let invalidating_annotations = state.annotations.clone();
    let managed_catalog_config = state.registry_config.clone();
    let dataset_change_hook = Arc::new(move |dataset: &DatasetId, root: &Path| {
        catalog_routes::mark_managed_catalog_generation(&managed_catalog_config, root)?;
        evicting_sessions.evict_dataset(dataset.as_str(), root)?;
        let changed = HashSet::from([root.to_owned()]);
        invalidating_features.invalidate_roots(&changed)?;
        invalidating_annotations.invalidate_roots(&changed)?;
        Ok(())
    });
    let validating_versions = state.sessions.dataset_versions.clone();
    let input_version_validator = Arc::new(move |dataset: &DatasetId, expected| {
        let current = validating_versions.version(dataset.as_str())?;
        if current == expected {
            Ok(())
        } else {
            Err(format!(
                "current publication is {}, not {}",
                current.0, expected.0
            ))
        }
    });
    state
        .jobs
        .recover(input_version_validator, vec![dataset_change_hook])?;
    // Reconcile the only cross-store operation by its shared durable identity.  Prepared
    // intents without matching SQLite tombstones never gained clear authority and are aborted;
    // matching pairs are resumed idempotently before the API is served.
    let clear_coordinator = state.jobs.coordinator();
    for (clear_id, job_ids) in clear_coordinator.prepared_clear_intents()? {
        clear_coordinator.reconcile_prepared_clear(
            &clear_id,
            state.auth.clear_tombstones_match(&clear_id, &job_ids)?,
        )?;
    }
    state
        .uploads
        .reconcile_leases(&state.jobs.active_job_ids()?)?;
    let app = app_router(state.clone(), args.cors_origin, args.page_dir);
    // Open the socket before scheduling the expensive recursive metadata scan. This makes the
    // page and health endpoints reachable while the initial registry is populated in the
    // background, even when the configured root is a high-latency network filesystem.
    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    let registry_state = state.clone();
    tokio::spawn(async move {
        // The feature store is new at startup. Do not clear entries that early users load while
        // the authoritative catalog walk is still running; they already came from current disk
        // contents. Explicit rescans and job publications still invalidate discovery below.
        if let Ok(mut status) = registry_state.catalog_scan.status.write() {
            status.running = true;
            status.mode = CatalogScanMode::Incremental;
            status.phase = "queued".into();
            status.started_at_ms = Some(unix_now_ms());
        }
        if let Err(error) = CatalogService::new(registry_state.clone())
            .rescan_now(false, false, CatalogScanMode::Incremental)
            .await
        {
            mark_catalog_scan_failed(&registry_state, error.into_message());
        } else {
            for root in registry_state
                .registry_config
                .sources
                .iter()
                .filter(|source| source.writable)
                .filter_map(|source| source.root.as_deref())
            {
                if let Err(error) = catalog_routes::retire_reconciled_catalog_moves(root) {
                    eprintln!("catalog move journal reconciliation failed: {error}");
                }
            }
        }
        let mut retry_publications = tokio::time::interval(Duration::from_secs(5));
        let mut verified_audits = tokio::time::interval(Duration::from_secs(60 * 60));
        // `interval` ticks immediately; the startup scan just completed, so schedule the first
        // unmanaged-root verification one hour from now instead of repeating it at once.
        verified_audits.tick().await;
        loop {
            let (received, audit_due) = tokio::select! {
                received = output_publications.recv() => (Some(received), false),
                _ = retry_publications.tick() => (None, false),
                _ = verified_audits.tick() => (None, true),
            };
            if audit_due {
                let status = registry_state.catalog_scan.status();
                let due = status
                    .next_full_audit_due_ms
                    .is_none_or(|due| due <= unix_now_ms());
                if due && !status.running {
                    if let Ok(mut status) = registry_state.catalog_scan.status.write() {
                        status.running = true;
                        status.mode = CatalogScanMode::FullAudit;
                        status.phase = "queued".into();
                        status.started_at_ms = Some(unix_now_ms());
                    }
                    if let Err(error) = CatalogService::new(registry_state.clone())
                        .rescan_now(true, true, CatalogScanMode::FullAudit)
                        .await
                    {
                        mark_catalog_scan_failed(&registry_state, error.into_message());
                    }
                }
                continue;
            }
            let publications = match received {
                None | Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    registry_state.jobs.publication_coordinator().pending()
                }
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Some(Ok(publication)) => vec![publication],
            };
            for publication in publications {
                if let Ok(mut status) = registry_state.catalog_scan.status.write() {
                    status.running = true;
                    status.mode = CatalogScanMode::Publication;
                    status.phase = "queued".into();
                    status.started_at_ms = Some(unix_now_ms());
                }
                let publication_id = publication.publication_id.clone();
                match CatalogService::new(registry_state.clone())
                    .publish(publication)
                    .await
                {
                    Ok(_) => {
                        if let Err(message) = registry_state
                            .jobs
                            .publication_coordinator()
                            .acknowledge(&publication_id)
                        {
                            mark_catalog_scan_failed(&registry_state, message);
                        }
                    }
                    Err(error) => mark_catalog_scan_failed(&registry_state, error.into_message()),
                }
            }
        }
    });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

fn default_state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/reviews"))
}

fn default_job_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/jobs"))
}

fn default_auth_db() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/auth.sqlite3"))
}

fn run_admin_command(auth: &AuthStore, command: Command) -> Result<(), String> {
    match command {
        Command::Users { command } => match command {
            UserCommand::Add {
                username,
                password_stdin,
                readonly,
            } => auth.add_user(&username, &read_password(password_stdin, true)?, readonly)?,
            UserCommand::Readonly { username, off } => auth.set_readonly(&username, !off)?,
            UserCommand::Guest { command } => match command {
                GuestCommand::Enable { writable } => auth.set_guest(true, writable)?,
                GuestCommand::Disable => auth.set_guest(false, false)?,
            },
            UserCommand::SetPassword {
                username,
                password_stdin,
            } => auth.set_password(&username, &read_password(password_stdin, true)?)?,
            UserCommand::Disable { username } => auth.disable_user(&username)?,
            UserCommand::List => {
                for user in auth.users()? {
                    let mut flags = vec![if user.enabled { "enabled" } else { "disabled" }];
                    if user.readonly {
                        flags.push("readonly");
                    }
                    if user.passwordless {
                        flags.push("passwordless-guest");
                    }
                    println!("{}\t{}", user.username, flags.join(","));
                }
            }
        },
    }
    Ok(())
}

fn read_password(from_stdin: bool, confirm: bool) -> Result<String, String> {
    if from_stdin {
        let mut password = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut password)
            .map_err(|error| format!("read password: {error}"))?;
        return Ok(password.trim_end_matches(['\r', '\n']).to_owned());
    }
    let password = rpassword::prompt_password("Password: ")
        .map_err(|error| format!("read password: {error}"))?;
    if confirm {
        let second = rpassword::prompt_password("Password again: ")
            .map_err(|error| format!("read password confirmation: {error}"))?;
        if password != second {
            return Err("passwords do not match".into());
        }
    }
    Ok(password)
}

fn app_router(
    state: AppState,
    cors_origins: Vec<HeaderValue>,
    page_dir: Option<PathBuf>,
) -> Router {
    let auth = state.auth.clone();
    let view_sessions = auth.clone();
    let router = Router::new()
        .bound_json_route::<endpoints::Health, _, _>(health)
        .bound_json_route::<endpoints::LegacyVesselTracingPreview, _, _>(vessel_tracing::preview)
        .bound_json_route::<endpoints::AuthSessionRoute, _, _>(auth_session)
        .bound_json_route::<endpoints::AuthLogin, _, _>(auth_login)
        .bound_json_route::<endpoints::AuthGuest, _, _>(auth_guest_login)
        .bound_json_route::<endpoints::AuthLogout, _, _>(auth_logout)
        .bound_json_route::<endpoints::AuthPolicy, _, _>(auth_policy)
        .bound_json_route::<endpoints::LegacyModelsList, _, _>(list_models)
        .bound_json_route::<endpoints::LegacyModelsAliasSet, _, _>(set_model_alias)
        .bound_json_route::<endpoints::LegacyModelsArchiveSet, _, _>(set_model_archived)
        .bound_transport_route::<endpoints::LegacyModelsPreviewArtifact, _, _>(
            get_model_preview_artifact,
        )
        .bound_json_route::<endpoints::LegacyAnnotationSnapshotsGet, _, _>(get_annotation_snapshot)
        .bound_transport_route::<endpoints::RenderFrame, _, _>(render_frame)
        .bound_transport_route::<endpoints::FrameSocket, _, _>(frame_socket)
        .bound_json_route::<endpoints::ListDatasets, _, _>(list_datasets)
        .bound_json_route::<endpoints::InvalidateDataset, _, _>(invalidate_dataset)
        .bound_json_route::<endpoints::CatalogDirectories, _, _>(list_catalog_directories)
        .bound_json_route::<endpoints::CatalogCreateDirectory, _, _>(create_catalog_directory)
        .bound_json_route::<endpoints::CatalogMove, _, _>(move_catalog_datasets)
        .bound_json_route::<endpoints::LegacyDatasetsScanStatus, _, _>(catalog_scan_status)
        .bound_json_route::<endpoints::LegacyDatasetsRescan, _, _>(rescan_datasets)
        .bound_json_route::<endpoints::LegacyDatasetsMetadataRefresh, _, _>(
            refresh_dataset_metadata_catalog,
        )
        .bound_json_route::<endpoints::LegacyDatasetsMetadataPatch, _, _>(patch_dataset_metadata)
        .bound_json_route::<endpoints::LegacyCollectionsList, _, _>(list_collections)
        .bound_json_route::<endpoints::LegacyCollectionsRescan, _, _>(rescan_collections)
        .bound_json_route::<endpoints::LegacyCollectionsGet, _, _>(get_collection)
        .bound_json_route::<endpoints::LegacyCollectionsRefreshMetadata, _, _>(
            refresh_collection_metadata,
        )
        .bound_json_route::<endpoints::LegacyCollectionsEmbedding, _, _>(get_collection_embedding)
        .bound_json_route::<endpoints::LegacyCollectionsQueryEmbedding, _, _>(
            query_collection_embedding,
        )
        .bound_json_route::<endpoints::LegacyCollectionsQueryHistogram, _, _>(
            query_collection_histogram,
        )
        .bound_json_route::<endpoints::LegacyCollectionsLookupObjects, _, _>(
            lookup_collection_objects,
        )
        .bound_transport_route::<endpoints::LegacyCollectionsObjectCrop, _, _>(
            get_collection_object_crop,
        )
        .bound_json_route::<endpoints::ListPlates, _, _>(list_plates)
        .bound_json_route::<endpoints::GetPlate, _, _>(get_plate)
        .bound_json_route::<endpoints::JobDefinitions, _, _>(job_definitions)
        .bound_json_route::<endpoints::LegacyJobsCompatibility, _, _>(job_definition_compatibility)
        .bound_json_route::<endpoints::CompatibleJobDefinitionsRoute, _, _>(
            compatible_job_definitions,
        )
        .bound_json_route::<endpoints::CreateJobLaunchDraft, _, _>(create_job_launch_draft)
        .bound_json_route::<endpoints::LegacyJobsDraftsGet, _, _>(get_job_launch_draft)
        .bound_json_route::<endpoints::LegacyJobsDraftsPatch, _, _>(patch_job_launch_draft)
        .bound_json_route::<endpoints::LegacyJobsDraftsDelete, _, _>(delete_job_launch_draft)
        .bound_json_route::<endpoints::SubmitJobBatch, _, _>(submit_job_batch)
        .bound_json_route::<endpoints::LegacyJobsBatchGet, _, _>(job_batch_summary)
        .bound_json_route::<endpoints::LegacyJobsBatchCancel, _, _>(cancel_job_batch)
        .bound_json_route::<endpoints::LegacyJobsOutputRoots, _, _>(job_output_roots)
        .bound_json_route::<endpoints::LegacyUploadsCreate, _, _>(create_upload)
        .bound_json_route::<endpoints::LegacyUploadsStatus, _, _>(get_upload)
        .bound_json_route::<endpoints::LegacyUploadsDelete, _, _>(delete_upload)
        .bound_json_route::<endpoints::LegacyUploadsComplete, _, _>(complete_upload)
        .bound_transport_layered_route::<endpoints::LegacyUploadsAppend, _, _, _>(
            append_upload,
            DefaultBodyLimit::max(UPLOAD_CHUNK_SIZE),
        )
        .bound_json_route::<endpoints::ListJobs, _, _>(list_jobs)
        .bound_json_route::<endpoints::SubmitJob, _, _>(submit_job)
        .bound_json_route::<endpoints::JobProjection, _, _>(job_projection)
        .bound_transport_route::<endpoints::LegacyJobsProjections, _, _>(
            job_projection_notifications,
        )
        .bound_json_route::<endpoints::LegacyJobsClearCompleted, _, _>(clear_completed_jobs)
        .bound_json_route::<endpoints::JobDetailRoute, _, _>(job_detail)
        .bound_json_route::<endpoints::LegacyJobsClear, _, _>(clear_job)
        .bound_json_route::<endpoints::LegacyJobsProgress, _, _>(job_progress)
        .bound_json_route::<endpoints::LegacyJobsEvents, _, _>(job_events)
        .bound_json_route::<endpoints::LegacyJobsStdout, _, _>(job_stdout)
        .bound_json_route::<endpoints::LegacyJobsStderr, _, _>(job_stderr)
        .bound_transport_route::<endpoints::LegacyJobsArtifact, _, _>(job_artifact)
        .bound_json_route::<endpoints::LegacyJobsCancel, _, _>(cancel_job)
        .bound_json_route::<endpoints::LegacyJobsPause, _, _>(pause_job)
        .bound_json_route::<endpoints::LegacyJobsResume, _, _>(resume_job)
        .bound_json_route::<endpoints::LegacyJobsApprove, _, _>(approve_job_review)
        .bound_json_route::<endpoints::LegacyJobsReject, _, _>(reject_job_review)
        .bound_json_route::<endpoints::LegacyJobsPreview, _, _>(job_label_preview)
        .bound_transport_route::<endpoints::LegacyJobsPreviewTile, _, _>(job_label_preview_tile)
        .bound_transport_route::<endpoints::LegacyJobsPreviewPlaneTile, _, _>(
            job_label_preview_plane_tile,
        )
        .bound_json_route::<endpoints::LegacyJobsRetryCleanup, _, _>(retry_job_cleanup)
        .bound_json_route::<endpoints::LegacyJobsRetry, _, _>(retry_job)
        .bound_transport_route::<endpoints::LegacyDatasetZarr, _, _>(read_zarr_asset)
        .bound_transport_route::<endpoints::LegacyDatasetTile, _, _>(dataset_xy_tile)
        .bound_transport_route::<endpoints::LegacyDatasetsThumbnail, _, _>(dataset_thumbnail)
        .bound_json_route::<endpoints::LegacyDatasetImageDescriptor, _, _>(dataset_image_descriptor)
        .bound_json_route::<endpoints::LegacyDatasetMetadataGet, _, _>(dataset_image_metadata)
        .bound_json_route::<endpoints::LegacyDatasetMetadataReplace, _, _>(
            replace_dataset_image_metadata,
        )
        .bound_transport_route::<endpoints::LegacyDatasetPlaneTile, _, _>(dataset_plane_tile)
        .bound_json_route::<endpoints::LegacyDatasetFeatures, _, _>(dataset_features)
        .bound_json_route::<endpoints::LegacyAnnotationSnapshotsList, _, _>(
            list_annotation_snapshots,
        )
        .bound_json_route::<endpoints::LegacyAnnotationSnapshotsCreate, _, _>(
            create_annotation_snapshot,
        )
        .bound_json_route::<endpoints::LegacyMoviesList, _, _>(list_movies)
        .bound_json_route::<endpoints::LegacyMoviesCreate, _, _>(create_movie)
        .bound_json_route::<endpoints::LegacyMoviesGet, _, _>(get_movie)
        .bound_json_route::<endpoints::LegacyMoviesUpdate, _, _>(update_movie)
        .bound_json_route::<endpoints::LegacyMoviesDelete, _, _>(delete_movie)
        .bound_transport_route::<endpoints::LegacyMoviesThumbnail, _, _>(movie_keyframe_thumbnail)
        .bound_json_route::<endpoints::LegacyBookmarksList, _, _>(list_bookmarks)
        .bound_json_route::<endpoints::LegacyBookmarksCreate, _, _>(create_bookmark)
        .bound_json_route::<endpoints::LegacyBookmarksGet, _, _>(get_bookmark)
        .bound_json_route::<endpoints::LegacyBookmarksUpdate, _, _>(update_bookmark)
        .bound_json_route::<endpoints::LegacyBookmarksDelete, _, _>(delete_bookmark)
        .bound_json_route::<endpoints::LegacyBookmarksShare, _, _>(share_bookmark)
        .bound_json_route::<endpoints::LegacySharedViewsList, _, _>(list_shared_views)
        .bound_json_route::<endpoints::LegacySharedViewsCreate, _, _>(share_current_view)
        .bound_json_route::<endpoints::LegacySharedViewsGet, _, _>(get_shared_view)
        .bound_json_route::<endpoints::LegacySharedViewsRevoke, _, _>(revoke_shared_view)
        .bound_json_route::<endpoints::LegacySamWorkAreaList, _, _>(list_sam_work_areas)
        .bound_json_route::<endpoints::LegacySamWorkAreaCreate, _, _>(create_sam_work_area)
        .bound_json_route::<endpoints::LegacySamWorkAreaRead, _, _>(get_sam_work_area)
        .bound_json_route::<endpoints::LegacySamWorkAreaEdit, _, _>(update_sam_work_area)
        .bound_json_route::<endpoints::LegacySamWorkAreaDelete, _, _>(delete_sam_work_area)
        .bound_transport_route::<endpoints::LegacySamWorkAreaPreview, _, _>(
            get_sam_work_area_preview,
        )
        .bound_json_route::<endpoints::LegacySamWorkAreaClear, _, _>(clear_sam_work_area)
        .bound_transport_route::<endpoints::LegacySamPreview, _, _>(sam_preview)
        .bound_json_route::<endpoints::LegacySamMaskSessionCreate, _, _>(create_sam_mask_session)
        .bound_transport_layered_route::<endpoints::LegacySamMaskSessionEdit, _, _, _>(
            patch_sam_mask_session,
            DefaultBodyLimit::max(MAX_SAM_MASK_PATCH_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacySamMaskSessionDelete, _, _, _>(
            delete_sam_mask_session,
            DefaultBodyLimit::max(MAX_SAM_MASK_PATCH_BYTES),
        )
        .bound_json_route::<endpoints::LegacySamAccept, _, _>(sam_accept)
        .bound_json_route::<endpoints::LegacySamPropagationStart, _, _>(sam_start_propagation)
        .bound_json_route::<endpoints::LegacySamPropagationStatus, _, _>(sam_propagation_status)
        .bound_json_route::<endpoints::LegacySamPropagationCancel, _, _>(sam_cancel_propagation)
        .bound_transport_route::<endpoints::LegacySamPropagationSlice, _, _>(sam_propagation_slice)
        .bound_json_route::<endpoints::LegacySamPropagationCorrect, _, _>(sam_correct_propagation)
        .bound_json_route::<endpoints::LegacySamPropagationCommit, _, _>(sam_commit_propagation)
        .bound_transport_layered_route::<endpoints::LegacyLabelsRawPlaneTile, _, _, _>(
            dataset_label_plane_ids,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::LegacyLabelsValue, _, _>(dataset_label_value)
        .bound_transport_layered_route::<endpoints::LegacyObjectsQuery, _, _, _>(
            dataset_objects,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::LegacyObjectsRow, _, _>(dataset_object_row)
        .bound_json_route::<endpoints::TrackingTrack, _, _>(dataset_tracking_track)
        .bound_json_route::<endpoints::TrackingLineage, _, _>(dataset_tracking_lineage)
        .bound_json_route::<endpoints::TrackingOverview, _, _>(dataset_tracking_overview)
        .bound_json_route::<endpoints::TrackingAnnotations, _, _>(dataset_lineage_annotations)
        .bound_json_route::<endpoints::TrackingAnnotationsMutate, _, _>(
            mutate_dataset_lineage_annotations,
        )
        .bound_json_route::<endpoints::TrackingResolve, _, _>(dataset_tracking_resolve)
        .bound_json_route::<endpoints::TrackingTrails, _, _>(dataset_tracking_trails)
        .bound_json_route::<endpoints::TrackingSeries, _, _>(dataset_tracking_series)
        .bound_json_route::<endpoints::TrackingSeriesBatch, _, _>(dataset_tracking_series_batch)
        .bound_json_route::<endpoints::TrackingBand, _, _>(dataset_tracking_band)
        .bound_json_route::<endpoints::TrackingEdits, _, _>(mutate_dataset_tracking)
        .bound_json_route::<endpoints::LegacyObjectsItem, _, _>(dataset_object_item)
        .bound_json_route::<endpoints::LegacyObjectsReview, _, _>(dataset_object_review)
        .bound_json_route::<endpoints::LegacyObjectsReviewEdit, _, _>(mutate_dataset_object_review)
        .bound_json_route::<endpoints::ObjectGatePlot, _, _>(dataset_object_gate_plot)
        .bound_json_route::<endpoints::ObjectGateEvaluate, _, _>(dataset_object_gate_evaluate)
        .bound_transport_route::<endpoints::ObjectExport, _, _>(dataset_object_export)
        .bound_json_route::<endpoints::ObjectReviewFromGate, _, _>(
            mutate_dataset_object_review_from_gate,
        )
        .bound_json_route::<endpoints::LegacySegmentationsTrash, _, _>(trash_dataset_segmentation)
        .bound_json_route::<endpoints::LegacyLabelsReview, _, _>(dataset_label_review)
        .bound_json_route::<endpoints::LegacyLabelsReviewEdit, _, _>(mutate_dataset_label_review)
        .bound_json_route::<endpoints::LegacyLabelsReviewItem, _, _>(dataset_label_review_item)
        .bound_json_route::<endpoints::SegmentMapStatusRoute, _, _>(dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapMerge, _, _>(merge_dataset_segments)
        .bound_json_route::<endpoints::SegmentMapUndo, _, _>(undo_dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapRedo, _, _>(redo_dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapSplit, _, _>(split_dataset_segment)
        .bound_json_route::<endpoints::SegmentMapDetach, _, _>(detach_dataset_fragment)
        .bound_json_route::<endpoints::LegacyLabelsPaint, _, _>(paint_dataset_label)
        .bound_json_route::<endpoints::SegmentInfoRoute, _, _>(dataset_segment_info)
        .bound_json_route::<endpoints::LegacySegmentationsTrashList, _, _>(
            dataset_segmentation_trash,
        )
        .bound_json_route::<endpoints::LegacySegmentationsRestore, _, _>(
            restore_dataset_segmentation,
        )
        .bound_json_route::<endpoints::LegacyDatasetRegions, _, _>(dataset_region_counts)
        .bound_json_route::<endpoints::LegacyDatasetPlaneProfile, _, _>(dataset_plane_profile)
        .bound_json_route::<endpoints::LegacyDisplayChannels, _, _>(dataset_channels)
        .bound_json_route::<endpoints::LegacyDisplayChannelEdit, _, _>(set_dataset_channel)
        .bound_json_route::<endpoints::LegacyAnnotationsInstanceSources, _, _>(
            instance_annotation_layers,
        )
        .bound_json_route::<endpoints::LegacyAnnotationsInstanceOwners, _, _>(
            instance_annotation_owners,
        )
        .bound_json_route::<endpoints::LegacyDatasetImageGroup, _, _>(dataset_image_group)
        .bound_json_route::<endpoints::LegacyDisplayLayerAdd, _, _>(add_dataset_layer)
        .bound_json_route::<endpoints::LegacyDisplayLayersState, _, _>(
            set_dataset_image_display_state,
        )
        .bound_json_route::<endpoints::LegacyDisplayLayerRemove, _, _>(remove_dataset_layer)
        .bound_json_route::<endpoints::LegacyDisplayLayerVisibility, _, _>(
            set_dataset_layer_visibility,
        )
        .bound_json_route::<endpoints::LegacyDisplayLayerOrder, _, _>(move_dataset_layer)
        .bound_json_route::<endpoints::LegacyDisplayLayerTransform, _, _>(
            set_dataset_layer_transform,
        )
        .bound_json_route::<endpoints::LegacyDisplayLayerPlacement, _, _>(
            set_dataset_layer_placement,
        )
        .bound_json_route::<endpoints::LegacyDisplayComparisonRestore, _, _>(
            restore_image_comparison,
        )
        .bound_transport_route::<endpoints::LegacyDisplayInstanceOverlays, _, _>(
            dataset_instance_overlays,
        )
        .bound_transport_route::<endpoints::LegacyObjectsMarkers3d, _, _>(dataset_object_markers)
        .bound_transport_layered_route::<endpoints::LegacyPhysicalObjectsList, _, _, _>(
            physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_transport_layered_route::<endpoints::LegacyPhysicalObjectsImport, _, _, _>(
            import_physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_transport_layered_route::<endpoints::LegacyPhysicalObjectsClear, _, _, _>(
            clear_physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_json_route::<endpoints::LegacyPhysicalObjectsDisplay, _, _>(edit_physical_object)
        .bound_json_route::<endpoints::LegacyPhysicalObjectsDelete, _, _>(remove_physical_object)
        .bound_json_route::<endpoints::LegacyAnnotationsLayers, _, _>(annotation_layers)
        .bound_json_route::<endpoints::LegacyAnnotationsLayerCreate, _, _>(create_annotation_layer)
        .bound_json_route::<endpoints::LegacyAnnotationsProjection, _, _>(annotation_projection)
        .bound_json_route::<endpoints::LegacyLandmarksSurfacePick, _, _>(landmark_surface_pick)
        .bound_json_route::<endpoints::LegacyAnnotationsRoiTables, _, _>(annotation_roi_tables)
        .bound_json_route::<endpoints::LegacyAnnotationsRoiImport, _, _>(import_annotation_roi)
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsLayer, _, _, _>(
            annotation_layer,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsAdd, _, _, _>(
            add_annotation,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsLayerDelete, _, _, _>(
            delete_annotation_layer,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsGeojsonExport, _, _, _>(
            export_annotation_geojson,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsGeojsonImport, _, _, _>(
            import_annotation_geojson,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsStateReplace, _, _, _>(
            replace_annotation_state,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_json_route::<endpoints::LegacyDisplayAnnotationVisibility, _, _>(
            set_annotation_visibility,
        )
        .bound_json_route::<endpoints::LegacyAnnotationsSave, _, _>(save_annotation_layer)
        .bound_json_route::<endpoints::LegacyAnnotationsSaveTo, _, _>(save_annotation_to)
        .bound_json_route::<endpoints::LegacyAnnotationsSaveRoi, _, _>(save_annotation_roi)
        .bound_json_route::<endpoints::LegacyAnnotationsRenest, _, _>(renest_annotation_layer)
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsUpdate, _, _, _>(
            update_annotation,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::LegacyAnnotationsDelete, _, _, _>(
            delete_annotation,
            DefaultBodyLimit::max(annotation_store::MAX_ANNOTATION_BYTES),
        )
        .bound_json_route::<endpoints::LegacyAnnotationsDetach, _, _>(detach_annotation)
        .bound_json_route::<endpoints::GetSceneSettings, _, _>(dataset_settings)
        .bound_json_route::<endpoints::SetSceneSettings, _, _>(set_dataset_settings)
        .bound_json_route::<endpoints::LegacyPortablePlan, _, _>(browser_scene_plan)
        .bound_json_route::<endpoints::LegacyPortableSourcePlan, _, _>(browser_source_plan)
        .bound_transport_layered_route::<endpoints::LegacyPortableChunks, _, _, _>(
            browser_scene_chunks,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_transport_layered_route::<endpoints::LegacyPortableSourceChunks, _, _, _>(
            browser_source_chunks,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::LegacyPortableSourceStreamRetire, _, _>(retire_source_stream)
        // A route layer, so the gate sees the matched route pattern it looks the policy up by.
        .route_layer(middleware::from_fn_with_state(auth, auth_gate))
        .route_layer(middleware::from_fn_with_state(
            view_sessions,
            isolate_view_recipe,
        ))
        .with_state(state)
        .layer(
            CorsLayer::new()
                .allow_origin(cors_origins)
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ])
                .allow_headers([
                    header::CONTENT_TYPE,
                    HeaderName::from_static("x-rozt-view"),
                    HeaderName::from_static(auth_store::CSRF_HEADER_NAME),
                ])
                .allow_credentials(true),
        );
    match page_dir {
        // Static files only where no API route matched; `index.html` for directory requests.
        Some(dir) => router
            .fallback_service(ServeDir::new(dir))
            // Trunk fingerprints assets and replaces index.html atomically. Revalidation keeps a
            // browser from pairing a cached index with assets removed by a later build. Static
            // files still use conditional requests, so an unchanged 50 MiB Wasm file returns 304.
            .layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            )),
        None => router,
    }
}

/// Handler-side representation of the shared, machine-readable error contract.
#[derive(Debug)]
struct CanonicalApiError {
    status: StatusCode,
    problem: newvolim_protocol::ApiProblem,
}

impl CanonicalApiError {
    fn new(status: StatusCode, message: String) -> Self {
        Self::from((status, message))
    }

    fn into_message(self) -> String {
        self.problem.message
    }

    fn into_parts(self) -> (StatusCode, String) {
        (self.status, self.problem.message)
    }
}

impl From<(StatusCode, String)> for CanonicalApiError {
    fn from((status, message): (StatusCode, String)) -> Self {
        let code = match status {
            StatusCode::BAD_REQUEST => "badRequest",
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::NOT_FOUND => "notFound",
            StatusCode::CONFLICT => "conflict",
            StatusCode::PAYLOAD_TOO_LARGE => "payloadTooLarge",
            StatusCode::TOO_MANY_REQUESTS => "tooManyRequests",
            status if status.is_server_error() => "serverError",
            _ => "requestFailed",
        };
        Self {
            status,
            problem: newvolim_protocol::ApiProblem::new(code, message),
        }
    }
}

impl IntoResponse for CanonicalApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.problem)).into_response()
    }
}

fn canonical_internal(message: impl Into<String>) -> CanonicalApiError {
    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.into())
}

mod dataset_api;
use dataset_api::add_annotation;
use dataset_api::add_dataset_layer;
#[cfg(test)]
use dataset_api::annotation_dataset;
use dataset_api::annotation_layer;
use dataset_api::annotation_layers;
use dataset_api::annotation_projection;
use dataset_api::annotation_roi_tables;
use dataset_api::apply_channel_edit;
use dataset_api::apply_layer_visibility;
use dataset_api::bind_instance_annotations;
use dataset_api::browser_scene_chunks;
use dataset_api::browser_scene_plan;
use dataset_api::browser_source_chunks;
use dataset_api::browser_source_plan;
use dataset_api::catalog_metadata;
use dataset_api::clear_physical_objects;
use dataset_api::create_annotation_layer;
use dataset_api::dataset_channels;
use dataset_api::dataset_image_descriptor;
use dataset_api::dataset_image_group;
use dataset_api::dataset_image_metadata;
use dataset_api::dataset_instance_overlays;
use dataset_api::dataset_object_markers;
use dataset_api::dataset_settings;
use dataset_api::delete_annotation;
use dataset_api::delete_annotation_layer;
use dataset_api::detach_annotation;
use dataset_api::edit_physical_object;
use dataset_api::export_annotation_geojson;
use dataset_api::health;
use dataset_api::import_annotation_geojson;
use dataset_api::import_annotation_roi;
use dataset_api::import_physical_objects;
use dataset_api::instance_annotation_layers;
use dataset_api::instance_annotation_owners;
use dataset_api::landmark_surface_pick;
use dataset_api::metadata_key_summaries;
use dataset_api::move_dataset_layer;
#[cfg(test)]
use dataset_api::parse_focus_query;
#[cfg(test)]
use dataset_api::parse_orientation_query;
use dataset_api::patch_dataset_metadata;
use dataset_api::physical_objects;
use dataset_api::placed_instance_overlays;
use dataset_api::protocol_metadata_document;
use dataset_api::remove_dataset_layer;
use dataset_api::remove_physical_object;
use dataset_api::renest_annotation_layer;
use dataset_api::replace_annotation_state;
use dataset_api::replace_dataset_image_metadata;
use dataset_api::resolved_image_group;
use dataset_api::restore_image_comparison;
use dataset_api::retire_source_stream;
use dataset_api::save_annotation_layer;
use dataset_api::save_annotation_roi;
use dataset_api::save_annotation_to;
use dataset_api::scene_settings;
use dataset_api::set_annotation_visibility;
use dataset_api::set_dataset_channel;
use dataset_api::set_dataset_image_display_state;
use dataset_api::set_dataset_layer_placement;
use dataset_api::set_dataset_layer_transform;
use dataset_api::set_dataset_layer_visibility;
use dataset_api::set_dataset_settings;
use dataset_api::update_annotation;
use dataset_api::validated_image_placement;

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

mod job_routes;
use job_routes::append_upload;
use job_routes::approve_job_review;
use job_routes::cancel_job;
use job_routes::cancel_job_batch;
use job_routes::clear_completed_jobs;
use job_routes::clear_job;
use job_routes::compatible_job_definitions;
use job_routes::complete_upload;
use job_routes::create_job_launch_draft;
use job_routes::create_upload;
use job_routes::delete_job_launch_draft;
use job_routes::delete_upload;
use job_routes::get_job_launch_draft;
use job_routes::get_upload;
use job_routes::job_artifact;
use job_routes::job_batch_summary;
use job_routes::job_definition_compatibility;
use job_routes::job_definitions;
use job_routes::job_detail;
use job_routes::job_events;
use job_routes::job_label_preview;
use job_routes::job_label_preview_plane_tile;
use job_routes::job_label_preview_tile;
use job_routes::job_output_roots;
use job_routes::job_progress;
use job_routes::job_projection;
use job_routes::job_projection_notifications;
use job_routes::job_stderr;
use job_routes::job_stdout;
use job_routes::list_jobs;
use job_routes::patch_job_launch_draft;
use job_routes::pause_job;
use job_routes::reject_job_review;
use job_routes::resume_job;
use job_routes::retry_job;
use job_routes::retry_job_cleanup;
use job_routes::submit_job;
use job_routes::submit_job_batch;

mod catalog_routes;
#[cfg(test)]
use catalog_routes::catalog_directories;
#[cfg(test)]
use catalog_routes::catalog_directory;
use catalog_routes::catalog_scan_status;
use catalog_routes::create_catalog_directory;
#[cfg(test)]
use catalog_routes::dataset_publication_changed;
use catalog_routes::get_plate;
use catalog_routes::invalidate_dataset;
use catalog_routes::list_catalog_directories;
use catalog_routes::list_datasets;
use catalog_routes::list_plates;
use catalog_routes::mark_catalog_scan_failed;
use catalog_routes::move_catalog_datasets;
#[cfg(test)]
use catalog_routes::move_catalog_paths;
#[cfg(test)]
use catalog_routes::plate_detail;
use catalog_routes::refresh_dataset_metadata_catalog;
use catalog_routes::rescan_datasets;
use catalog_routes::restore_persisted_catalog;
#[cfg(test)]
use catalog_routes::validate_catalog_components;
use catalog_routes::CatalogService;

mod sam_routes;
use sam_routes::apply_sam_image_recipe;
use sam_routes::clear_sam_work_area;
use sam_routes::create_sam_mask_session;
use sam_routes::create_sam_work_area;
use sam_routes::delete_sam_mask_session;
use sam_routes::delete_sam_work_area;
use sam_routes::get_sam_work_area;
use sam_routes::get_sam_work_area_preview;
use sam_routes::list_sam_work_areas;
use sam_routes::patch_sam_mask_session;
use sam_routes::sam_accept;
use sam_routes::sam_cancel_propagation;
use sam_routes::sam_commit_propagation;
use sam_routes::sam_correct_propagation;
use sam_routes::sam_preview;
use sam_routes::sam_propagation_slice;
use sam_routes::sam_propagation_status;
use sam_routes::sam_start_propagation;
use sam_routes::update_sam_work_area;

struct OwnedSamXySlice {
    z: usize,
    width: usize,
    height: usize,
    origin_xy: [f64; 2],
    extent_xy: [f64; 2],
    runs: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PlateRecord {
    summary: PlateListEntry,
    directory: PathBuf,
    metadata: serde_json::Value,
    #[serde(skip, default)]
    detail: Option<PlateDetail>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PlateCatalog {
    records: Vec<PlateRecord>,
}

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

mod dataset_routes;
use dataset_routes::apply_tile_recipe;
use dataset_routes::dataset_features;
use dataset_routes::dataset_label_plane_ids;
use dataset_routes::dataset_label_review;
use dataset_routes::dataset_label_review_item;
use dataset_routes::dataset_label_value;
use dataset_routes::dataset_lineage_annotations;
use dataset_routes::dataset_object_export;
use dataset_routes::dataset_object_gate_evaluate;
use dataset_routes::dataset_object_gate_plot;
use dataset_routes::dataset_object_item;
use dataset_routes::dataset_object_review;
use dataset_routes::dataset_object_row;
use dataset_routes::dataset_objects;
use dataset_routes::dataset_plane_profile;
use dataset_routes::dataset_plane_tile;
use dataset_routes::dataset_region_counts;
use dataset_routes::dataset_segment_info;
use dataset_routes::dataset_segment_map;
use dataset_routes::dataset_segmentation_trash;
use dataset_routes::dataset_thumbnail;
use dataset_routes::dataset_tracking_band;
use dataset_routes::dataset_tracking_lineage;
use dataset_routes::dataset_tracking_overview;
use dataset_routes::dataset_tracking_resolve;
use dataset_routes::dataset_tracking_series;
use dataset_routes::dataset_tracking_series_batch;
use dataset_routes::dataset_tracking_track;
use dataset_routes::dataset_tracking_trails;
use dataset_routes::dataset_xy_tile;
use dataset_routes::detach_dataset_fragment;
use dataset_routes::merge_dataset_segments;
use dataset_routes::mutate_dataset_label_review;
use dataset_routes::mutate_dataset_lineage_annotations;
use dataset_routes::mutate_dataset_object_review;
use dataset_routes::mutate_dataset_object_review_from_gate;
use dataset_routes::mutate_dataset_tracking;
use dataset_routes::paint_dataset_label;
#[cfg(test)]
use dataset_routes::parse_profile_channels;
#[cfg(test)]
use dataset_routes::parse_xy_tile_windows;
use dataset_routes::read_zarr_asset;
use dataset_routes::redo_dataset_segment_map;
use dataset_routes::restore_dataset_segmentation;
use dataset_routes::split_dataset_segment;
use dataset_routes::trash_dataset_segmentation;
use dataset_routes::undo_dataset_segment_map;
use dataset_routes::XY_TILE_EDGE;

type LabelValueQuery = endpoints::LabelValueQuery;
type RegionQuery = endpoints::RegionQuery;
type XyTileQuery = endpoints::XyTileQuery;
type ThumbnailQuery = endpoints::ThumbnailQuery;
type PlaneProfileQuery = endpoints::PlaneProfileQuery;

mod catalog_discovery;
use catalog_discovery::build_incremental_registry;
use catalog_discovery::dataset_list_entries;
#[cfg(test)]
use catalog_discovery::discover_catalog_source;
use catalog_discovery::facts_declare_multiscales;
use catalog_discovery::facts_declare_overlay;
use catalog_discovery::facts_overlay_source;
use catalog_discovery::hydrate_dataset_metadata;
use catalog_discovery::is_dataset_name;
use catalog_discovery::parse_catalog_sources;
use catalog_discovery::parse_dataset_registry;
use catalog_discovery::parse_job_output_roots;
use catalog_discovery::read_group_facts;
use catalog_discovery::unified_dataset_name;
use catalog_discovery::unique_catalog_source_id;
use catalog_discovery::walk_catalog_subtree;
use catalog_discovery::with_overlay_entries;
use catalog_discovery::zarr_asset_path;

/// Everything discoverable during one filesystem pass. Paths, rather than browser IDs, are
/// cached so naming and authorization remain deterministic when configuration changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct UnifiedCatalogDiscovery {
    datasets: Vec<PathBuf>,
    overlays: Vec<DiscoveredOverlay>,
    plates: Vec<PlateRecord>,
    collection_manifests: Vec<PathBuf>,
}

impl UnifiedCatalogDiscovery {
    fn append(&mut self, mut other: Self) {
        self.datasets.append(&mut other.datasets);
        self.overlays.append(&mut other.overlays);
        self.plates.append(&mut other.plates);
        self.collection_manifests
            .append(&mut other.collection_manifests);
    }

    fn sort(&mut self) {
        self.datasets.sort_unstable();
        self.datasets.dedup();
        self.overlays.sort_unstable_by(|a, b| a.root.cmp(&b.root));
        self.overlays.dedup_by(|a, b| a.root == b.root);
        self.plates
            .sort_by(|a, b| a.summary.path.cmp(&b.summary.path));
        self.plates.dedup_by(|a, b| a.directory == b.directory);
        self.collection_manifests.sort_unstable();
        self.collection_manifests.dedup();
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct DiscoveredOverlay {
    root: PathBuf,
    source: PathBuf,
}

#[derive(Debug)]
struct GroupFacts {
    attributes: serde_json::Value,
    node_type: Option<String>,
}

/// The single authority for classifying a filesystem node during full scans, incremental scans
/// and publication discovery.  Classification deliberately reads metadata once: callers must not
/// independently reinterpret Zarr v2 and v3 documents and then disagree about traversal.
#[derive(Debug)]
struct NgffNodeClassification {
    kind: NgffNodeKind,
    plate: Option<serde_json::Value>,
    ome_container: bool,
}

#[derive(Debug)]
enum NgffNodeKind {
    Image,
    Overlay { source: Option<PathBuf> },
    Array,
    Container,
}

struct NgffNodeClassifier;

impl NgffNodeClassifier {
    fn classify(directory: &Path) -> Result<NgffNodeClassification, Box<dyn std::error::Error>> {
        let facts = read_group_facts(directory)?;
        let plate = facts.as_ref().and_then(|facts| {
            facts
                .attributes
                .pointer("/ome/plate")
                .or_else(|| facts.attributes.get("plate"))
                .cloned()
        });
        let ome_container = facts
            .as_ref()
            .is_some_and(|facts| facts.attributes.get("ome").is_some());
        let kind = if facts.as_ref().is_some_and(facts_declare_multiscales) {
            NgffNodeKind::Image
        } else if facts.as_ref().is_some_and(facts_declare_overlay) {
            NgffNodeKind::Overlay {
                source: facts
                    .as_ref()
                    .and_then(|facts| facts_overlay_source(directory, facts)),
            }
        } else if directory.join(".zarray").is_file()
            || facts
                .as_ref()
                .is_some_and(|facts| facts.node_type.as_deref() == Some("array"))
        {
            NgffNodeKind::Array
        } else {
            NgffNodeKind::Container
        };
        Ok(NgffNodeClassification {
            kind,
            plate,
            ome_container,
        })
    }
}

mod render_routes;
#[cfg(test)]
use render_routes::close_render_session;
#[cfg(test)]
use render_routes::dataset_xyz_extent;
#[cfg(test)]
use render_routes::enqueue_render;
use render_routes::frame_socket;
use render_routes::render_dispatcher;
use render_routes::render_frame;
#[cfg(test)]
use render_routes::request_crosshair;
#[cfg(test)]
use render_routes::resolve_frame_dataset;
use render_routes::session_object_markers;
#[cfg(test)]
use render_routes::validate_frame_extent;
use render_routes::validate_render_extent;

struct SocketRenderCompletion {
    generation: u64,
    request: FrameRequest,
    preview_sent: bool,
    refinement_passes: u16,
    refinement: RefinementTelemetry,
    work: VolumeRenderWork,
    prepared_scene: Arc<std::sync::OnceLock<PreparedScientificScene>>,
    source_authorities: Vec<newvolim_protocol::LayerSourceAuthority>,
    result: Result<RenderOutput, CanonicalApiError>,
}

#[derive(Clone, Copy, Debug, Default)]
struct RefinementTelemetry {
    passes: u16,
    render_ms: f64,
    gpu_ms: f64,
    queue_ms: f64,
    /// Work since the last image sent to the browser. Long convergence publishes a checkpoint
    /// when this reaches the bounded interval; short convergence still emits only preview/final.
    since_present_ms: f64,
}

#[derive(Clone, Debug)]
struct PalaceNativeConfig {
    cpu_cache_bytes: usize,
    gpu_cache_bytes: u64,
    cached_datasets: usize,
    devices: Vec<usize>,
}

impl Default for PalaceNativeConfig {
    fn default() -> Self {
        Self {
            cpu_cache_bytes: 512 * 1024 * 1024,
            gpu_cache_bytes: 512 * 1024 * 1024,
            cached_datasets: 32,
            devices: vec![0],
        }
    }
}

enum PalaceNativeRequest {
    Render {
        root: PathBuf,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
        response: std::sync::mpsc::SyncSender<Result<PersistentRenderResult, String>>,
    },
    Refine {
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        frame_duration: Duration,
        response: std::sync::mpsc::SyncSender<Result<PersistentRefineResult, String>>,
    },
    Shutdown,
}

mod palace_native_service;
use palace_native_service::PalaceNativeService;

struct PalaceNativeWorker {
    requests: std::sync::mpsc::Sender<PalaceNativeRequest>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for PalaceNativeWorker {
    fn drop(&mut self) {
        // No service handles remain, so no producer can race this sentinel. Joining keeps the
        // Vulkan runtime alive until all of its driver-owned state has been destroyed instead of
        // letting process/test teardown race a detached render thread.
        let _ = self.requests.send(PalaceNativeRequest::Shutdown);
        if let Ok(thread) = self.thread.get_mut() {
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
}

mod prepared_scene_builder;
use prepared_scene_builder::PreparedSceneBuilder;

/// Frozen jobs already carry the exact annotation layers captured at submission. They still use
/// the same prepared-scene boundary as interactive and thumbnail rendering; only the annotation
/// provider differs from the live store.
pub(crate) fn prepare_frozen_scientific_scene(
    mut session: LocalSession,
    scene: &newvolim_protocol::SceneSnapshot,
    annotations: &[annotation_store::AnnotationLayer],
    features: &FeatureStore,
    feature_root: &Path,
) -> Result<PreparedScientificScene, String> {
    movie_job::apply_scene(&mut session, scene)?;
    let visible = annotations
        .iter()
        .filter(|layer| {
            scene
                .layers
                .iter()
                .find(|state| {
                    state.stable_key == format!("annotation:{}", layer.id)
                        || state.stable_key == format!("annotation:primary:{}", layer.id)
                })
                .map_or(layer.visible, |state| state.visible)
        })
        .flat_map(|layer| layer.annotations.iter().cloned())
        .collect::<Vec<_>>();
    session
        .set_qupath_annotations(&visible)
        .map_err(|error| error.to_string())?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("prepared export needs level-zero spacing")?
        .map(f64::from);
    let markers = features.object_markers(
        feature_root,
        &scene.object_overlays,
        spacing,
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
    )?;
    Ok(PreparedScientificScene {
        session: Some(session),
        markers,
    })
}

mod pending_jobs;
use pending_jobs::PendingJobs;
#[cfg(test)]
use pending_jobs::{
    MAX_PENDING_SESSIONS, PENDING_SESSION_LIMIT_MESSAGE, SESSION_CLOSED_MESSAGE, SUPERSEDED_MESSAGE,
};

#[cfg(test)]
mod tests;
