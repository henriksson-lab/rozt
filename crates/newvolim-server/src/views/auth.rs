//! Authentication middleware and session transport.

use crate::{
    access_policy,
    app_state::AuthRouteState,
    auth_store::{AuthStore, Identity},
    http::error::CanonicalApiError,
};
use axum::{
    body::Body,
    extract::{MatchedPath, State},
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use newvolim_protocol::{AccessClass, AuthSession, LoginRequest, OperationPolicy};

pub(crate) async fn auth_gate(
    State(auth): State<AuthStore>,
    matched: Option<MatchedPath>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_owned();
    let Some(operation) = matched
        .as_ref()
        .and_then(|matched| access_policy::lookup(&method, matched.as_str()))
    else {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "{method} {} is not an operation in the access policy",
                request.uri().path()
            ),
        )
            .into_response();
    };
    if operation.access == AccessClass::Public {
        return next.run(request).await;
    }
    let principal = match auth.principal(request.headers()) {
        Ok(Some(principal)) => principal,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "login required").into_response(),
        Err(message) => return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    };
    if !matches!(method.as_str(), "GET" | "HEAD") {
        match auth.verify_csrf(request.headers()) {
            Ok(true) => {}
            Ok(false) => {
                return (StatusCode::FORBIDDEN, "missing or invalid CSRF token").into_response();
            }
            Err(message) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
            }
        }
    }
    if !operation.access.permits(principal.readonly) {
        return (
            StatusCode::FORBIDDEN,
            format!("read-only account: {} is not permitted", operation.name),
        )
            .into_response();
    }
    if operation.audited {
        if let Err(message) = auth.audit(
            &principal.username,
            &format!("op:{}", operation.name),
            request.uri().path(),
        ) {
            return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
        }
    }
    request
        .extensions_mut()
        .insert(Identity(principal.username));
    next.run(request).await
}

pub(crate) async fn auth_policy(
    State(state): State<AuthRouteState>,
    headers: HeaderMap,
) -> Result<Json<Vec<OperationPolicy>>, CanonicalApiError> {
    let readonly = state
        .auth
        .principal(&headers)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?
        .is_some_and(|principal| principal.readonly);
    Ok(Json(
        access_policy::operations()
            .iter()
            .map(|operation| OperationPolicy {
                name: operation.name.to_owned(),
                method: operation.method.to_owned(),
                path: operation.path.to_owned(),
                access: operation.access,
                audited: operation.audited,
                allowed: operation.access.permits(readonly),
            })
            .collect(),
    ))
}

pub(crate) async fn auth_guest_login(
    State(state): State<AuthRouteState>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let (session, cookies) = state
        .auth
        .login_guest_at_source("guest-endpoint")
        .map_err(|message| CanonicalApiError::new(StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies)
}

fn session_response(
    session: AuthSession,
    cookies: Vec<String>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let mut headers = HeaderMap::new();
    for cookie in cookies {
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    Ok((headers, Json(session)))
}

pub(crate) async fn auth_session(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let (session, cookies) = state
        .auth
        .session_with_cookie_at_source(&headers, &peer.ip().to_string())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    session_response(session, cookies)
}

pub(crate) async fn auth_login(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(request): Json<LoginRequest>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let auth = state.auth.clone();
    let admission = auth
        .admit_login(&peer.ip().to_string(), &request.username)
        .map_err(|message| CanonicalApiError::new(StatusCode::TOO_MANY_REQUESTS, message))?;
    static LOGIN_WORKERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let permit = LOGIN_WORKERS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            CanonicalApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "login worker queue is full".to_owned(),
            )
        })?;
    let password = request.password;
    let (session, cookies) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth.login_admitted(admission, &password)
    })
    .await
    .map_err(|_| {
        CanonicalApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "login worker stopped".to_owned(),
        )
    })?
    .map_err(|message| CanonicalApiError::new(StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies)
}

pub(crate) async fn auth_logout(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let cookies = state
        .auth
        .logout(&headers)
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let mut response_headers = HeaderMap::new();
    for cookie in cookies {
        response_headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    let (session, replacement) = state
        .auth
        .session_with_cookie_at_source(&HeaderMap::new(), &peer.ip().to_string())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    for cookie in replacement {
        response_headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                CanonicalApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid replacement view cookie: {error}"),
                )
            })?,
        );
    }
    Ok((response_headers, Json(session)))
}
