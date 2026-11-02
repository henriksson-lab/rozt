//! Shared server service adapters and route registration helpers.
use super::{
    annotation_store, dataset_identity, delete, get, movie_job, patch, post, put, AuthStore, Body,
    FeatureStore, Handler, HashMap, LocalSession, Path, PreparedScientificScene, Request, Response,
    Router, SessionStore, State, StatusCode,
};
use crate::render::context::{REQUEST_VIEW_SCOPE, SCIENTIFIC_SESSION_STORE};
use axum::{middleware, response::IntoResponse};

/// The only method/path registration primitive. It is intentionally not a `Router` extension:
/// production call sites can register contracts only through one of the signature-binding
/// adapters above.
pub(super) fn register_contract_method<R, H, T, S>(router: Router<S>, handler: H) -> Router<S>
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

pub(super) fn current_view_scope() -> Option<newvolim_protocol::ViewSessionId> {
    REQUEST_VIEW_SCOPE.try_with(Clone::clone).ok().flatten()
}

pub(super) fn published_scientific_session(
    dataset: &str,
    root: &Path,
) -> Result<LocalSession, String> {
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

pub(super) fn scoped_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let scope = current_view_scope();
    tokio::task::spawn_blocking(move || REQUEST_VIEW_SCOPE.sync_scope(scope, work))
}

/// Admit synchronous durability work before it reaches Tokio's blocking pool. `spawn_blocking`
/// alone has an unbounded queue, so public upload/job requests must use this bounded front door.
pub(super) async fn bounded_storage<F, R>(work: F) -> Result<R, String>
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

pub(super) async fn isolate_view_recipe(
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
