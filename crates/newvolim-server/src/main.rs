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
    middleware::Next,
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

mod server_services;
use server_services::bounded_storage;
use server_services::current_view_scope;
use server_services::isolate_view_recipe;
pub(crate) use server_services::prepare_frozen_scientific_scene;
pub(crate) use server_services::published_scientific_revision;
use server_services::published_scientific_session;
pub(crate) use server_services::published_scientific_source_identity;
use server_services::register_contract_method;
use server_services::scoped_blocking;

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
    ScenePlanRequest, SceneSettings, SegmentationModelRevision, SegmentationPromptCapability,
    SelectedLabel3dRequest, SourceChunkScalar, SourcePlaneChunksRequest, TileDisplayRecipe,
    TrainSamDecoderJobPayload, UploadCreateRequest, UploadSessionSummary, VolumeRenderIntent,
    MAX_SAM_MASK_PATCH_BYTES, SAM_MASK_PATCH_CONTENT_TYPE, SAM_PREVIEW_BINARY_CONTENT_TYPE,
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

mod bootstrap;
#[cfg(test)]
use bootstrap::app_router;
use bootstrap::default_slice_axis;
pub use bootstrap::run;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedCheckpointDigest {
    bytes: u64,
    modified_ns: u128,
    revision_id: String,
}

mod checkpoint_digest_cache;
use checkpoint_digest_cache::CheckpointDigestCache;

mod app_state;
use app_state::{AppState, PersistedCatalogSnapshot, PersistedDatasetIdentity};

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

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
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
mod frame_encoding;
use frame_encoding::encode_palace_volume_transport;
use frame_encoding::encode_portable_volume_transport;
use frame_encoding::palace_native_markers;
use frame_encoding::palace_native_masks;
use frame_encoding::palace_native_scalar_request;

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
        #[cfg(feature = "renderer-portable")]
        {
            let chunks_before = session.chunk_cache_stats();
            let pages_before = session.page_cache_stats();
            let portable_gpu_before = session.portable_gpu_total_ms();
            let portable_phases_before = session.portable_host_phase_totals();
            let portable_started = Instant::now();
            let portable_result =
                execute_portable_render_plan(session, request, markers, &render_plan);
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
                        decode_ms: (portable_phases_after.decode_ms
                            - portable_phases_before.decode_ms)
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
                    finish_composition(&composition, &mut executed_composition).map_err(
                        |error| format!("portable composition contract failed: {error:?}"),
                    )?;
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

    fn unavailable_capability(capability: &str) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            problem: newvolim_protocol::ApiProblem::new(
                "unavailableCapability",
                format!("server capability `{capability}` is not installed"),
            ),
        }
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

mod pending_jobs;
use pending_jobs::PendingJobs;
#[cfg(test)]
use pending_jobs::{
    MAX_PENDING_SESSIONS, PENDING_SESSION_LIMIT_MESSAGE, SESSION_CLOSED_MESSAGE, SUPERSEDED_MESSAGE,
};

#[cfg(test)]
mod tests;
