//! Shared server service adapters and route registration helpers.
use crate::auth_store::ViewSessionStore;
use crate::render::context::{current_view_scope, REQUEST_VIEW_SCOPE};
use axum::{
    body::Body,
    extract::State,
    handler::Handler,
    http::{Request, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Router,
};
use std::collections::HashMap;
use std::sync::Arc;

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

pub(super) fn scoped_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let scope = current_view_scope();
    tokio::task::spawn_blocking(move || REQUEST_VIEW_SCOPE.sync_scope(scope, work))
}

/// Explicit process authority for bounded durability work. Tokio's blocking pool has an unbounded
/// queue, so job/upload mutation contexts receive this narrow capability from server bootstrap.
#[derive(Clone)]
pub(crate) struct BlockingWorkLimiter {
    slots: Arc<tokio::sync::Semaphore>,
}

impl BlockingWorkLimiter {
    pub(crate) fn new(capacity: usize) -> Result<Self, String> {
        if capacity == 0 {
            return Err("blocking work capacity must be nonzero".into());
        }
        Ok(Self {
            slots: Arc::new(tokio::sync::Semaphore::new(capacity)),
        })
    }

    pub(crate) async fn run<F, R>(&self, work: F) -> Result<R, String>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let permit = self
            .slots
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
}

pub(super) async fn isolate_view_recipe(
    State(view_sessions): State<ViewSessionStore>,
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
        Some(scope) => match view_sessions.validate(&scope) {
            Ok(scope) => Some(scope),
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        },
        None => None,
    };
    REQUEST_VIEW_SCOPE.scope(scope, next.run(request)).await
}

#[cfg(test)]
mod tests {
    use super::BlockingWorkLimiter;

    #[test]
    fn blocking_work_capacity_is_explicit_and_nonzero() {
        assert!(BlockingWorkLimiter::new(0).is_err());
        let limiter = BlockingWorkLimiter::new(3).unwrap();
        assert_eq!(limiter.slots.available_permits(), 3);
        assert_eq!(limiter.clone().slots.available_permits(), 3);
    }
}
