//! Authentication middleware and session transport.

use crate::{
    access_policy,
    app_state::AuthRouteState,
    auth_store::{
        AuditEventStore, AuthenticationService, BrowserCookiePolicy, Identity, IssuedSession,
        SessionSnapshot,
    },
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

pub const CSRF_HEADER_NAME: &str = "x-rozt-csrf";
const SESSION_COOKIE_NAME: &str = "rozt_session";
const CSRF_COOKIE_NAME: &str = "rozt_csrf";
const VIEW_COOKIE_NAME: &str = "rozt_view";

fn named_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|item| item.strip_prefix(&format!("{name}=")))
}

fn cookie(
    name: &str,
    value: &str,
    max_age: u64,
    http_only: bool,
    policy: BrowserCookiePolicy,
) -> String {
    let http_only = if http_only { "; HttpOnly" } else { "" };
    let secure = if policy.secure { "; Secure" } else { "" };
    format!("{name}={value}; Path=/{http_only}; SameSite=Lax; Max-Age={max_age}{secure}")
}

pub(crate) async fn auth_gate(
    State((auth, audit)): State<(AuthenticationService, AuditEventStore)>,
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
    let principal = match auth.principal(named_cookie(request.headers(), SESSION_COOKIE_NAME)) {
        Ok(Some(principal)) => principal,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "login required").into_response(),
        Err(message) => return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    };
    if !matches!(method.as_str(), "GET" | "HEAD") {
        match auth.verify_csrf(
            named_cookie(request.headers(), SESSION_COOKIE_NAME),
            named_cookie(request.headers(), CSRF_COOKIE_NAME),
            request
                .headers()
                .get(CSRF_HEADER_NAME)
                .and_then(|value| value.to_str().ok()),
        ) {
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
        if let Err(message) = audit.record(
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
        .authentication
        .principal(named_cookie(&headers, SESSION_COOKIE_NAME))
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
    let issued = state
        .authentication
        .login_guest_at_source("guest-endpoint")
        .map_err(|message| CanonicalApiError::new(StatusCode::UNAUTHORIZED, message))?;
    issued_session_response(issued, state.authentication.browser_cookie_policy())
}

fn response_with_cookies(
    session: AuthSession,
    cookies: impl IntoIterator<Item = String>,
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

fn issued_session_response(
    issued: IssuedSession,
    policy: BrowserCookiePolicy,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let credentials = issued.credentials;
    response_with_cookies(
        issued.session,
        [
            cookie(
                SESSION_COOKIE_NAME,
                &credentials.session_token,
                policy.session_max_age_seconds,
                true,
                policy,
            ),
            cookie(
                CSRF_COOKIE_NAME,
                &credentials.csrf_token,
                policy.session_max_age_seconds,
                false,
                policy,
            ),
            cookie(
                VIEW_COOKIE_NAME,
                credentials.view_session.as_str(),
                policy.view_max_age_seconds,
                true,
                policy,
            ),
        ],
    )
}

pub(crate) async fn auth_session(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let snapshot = state
        .authentication
        .session_at_source(
            named_cookie(&headers, SESSION_COOKIE_NAME),
            named_cookie(&headers, VIEW_COOKIE_NAME),
            &peer.ip().to_string(),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    session_snapshot_response(snapshot, state.authentication.browser_cookie_policy())
}

pub(crate) async fn auth_login(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(request): Json<LoginRequest>,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let auth = state.authentication.clone();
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
    let issued = tokio::task::spawn_blocking(move || {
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
    issued_session_response(issued, state.authentication.browser_cookie_policy())
}

pub(crate) async fn auth_logout(
    State(state): State<AuthRouteState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    state
        .authentication
        .logout(
            named_cookie(&headers, SESSION_COOKIE_NAME),
            named_cookie(&headers, VIEW_COOKIE_NAME),
        )
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let policy = state.authentication.browser_cookie_policy();
    let mut response_headers = HeaderMap::new();
    for cookie in [
        cookie(SESSION_COOKIE_NAME, "", 0, true, policy),
        cookie(CSRF_COOKIE_NAME, "", 0, false, policy),
        cookie(VIEW_COOKIE_NAME, "", 0, true, policy),
    ] {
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
    let replacement = state
        .authentication
        .session_at_source(None, None, &peer.ip().to_string())
        .map_err(|message| CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let view_session = replacement
        .issued_view_session
        .as_ref()
        .expect("session without a supplied scope must issue one");
    for cookie in [cookie(
        VIEW_COOKIE_NAME,
        view_session.as_str(),
        policy.view_max_age_seconds,
        true,
        policy,
    )] {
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
    Ok((response_headers, Json(replacement.session)))
}

fn session_snapshot_response(
    snapshot: SessionSnapshot,
    policy: BrowserCookiePolicy,
) -> Result<(HeaderMap, Json<AuthSession>), CanonicalApiError> {
    let cookies = snapshot.issued_view_session.iter().map(|scope| {
        cookie(
            VIEW_COOKIE_NAME,
            scope.as_str(),
            policy.view_max_age_seconds,
            true,
            policy,
        )
    });
    response_with_cookies(snapshot.session, cookies)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_adapter_parses_named_cookies_without_prefix_collisions() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static(
                "rozt_session_extra=wrong; rozt_session=session-token; rozt_csrf=csrf-token",
            ),
        );
        assert_eq!(
            named_cookie(&headers, SESSION_COOKIE_NAME),
            Some("session-token")
        );
        assert_eq!(named_cookie(&headers, CSRF_COOKIE_NAME), Some("csrf-token"));
        assert_eq!(named_cookie(&headers, VIEW_COOKIE_NAME), None);
    }

    #[test]
    fn http_adapter_preserves_cookie_security_and_visibility_policy() {
        let policy = BrowserCookiePolicy {
            secure: true,
            session_max_age_seconds: 3_600,
            view_max_age_seconds: 7_200,
        };
        assert_eq!(
            cookie(SESSION_COOKIE_NAME, "opaque", 3_600, true, policy),
            "rozt_session=opaque; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600; Secure"
        );
        assert_eq!(
            cookie(CSRF_COOKIE_NAME, "visible", 3_600, false, policy),
            "rozt_csrf=visible; Path=/; SameSite=Lax; Max-Age=3600; Secure"
        );
    }
}
