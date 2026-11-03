use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

/// Handler-side representation of the shared, machine-readable error contract.
#[derive(Debug)]
pub(crate) struct CanonicalApiError {
    status: StatusCode,
    problem: newvolim_protocol::ApiProblem,
}

impl CanonicalApiError {
    pub(crate) fn new(status: StatusCode, message: String) -> Self {
        Self::from((status, message))
    }

    pub(crate) fn into_message(self) -> String {
        self.problem.message
    }

    pub(crate) fn into_parts(self) -> (StatusCode, String) {
        (self.status, self.problem.message)
    }

    pub(crate) fn unavailable_capability(capability: &str) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            problem: newvolim_protocol::ApiProblem::new(
                "unavailableCapability",
                format!("server capability `{capability}` is not installed"),
            ),
        }
    }

    pub(crate) fn revision_conflict(message: String, current_revision: u64) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            problem: newvolim_protocol::ApiProblem::revision_conflict(message, current_revision),
        }
    }

    pub(crate) fn unrenderable(message: String) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            problem: newvolim_protocol::ApiProblem::unrenderable(message),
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

impl From<crate::catalog::service::CatalogAccessError> for CanonicalApiError {
    fn from(error: crate::catalog::service::CatalogAccessError) -> Self {
        let status = match error.kind {
            crate::catalog::service::CatalogAccessErrorKind::NotFound => StatusCode::NOT_FOUND,
            crate::catalog::service::CatalogAccessErrorKind::Internal => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self::new(status, error.message)
    }
}

impl IntoResponse for CanonicalApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.problem)).into_response()
    }
}

pub(crate) fn canonical_internal(message: impl Into<String>) -> CanonicalApiError {
    CanonicalApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrenderable_error_preserves_machine_readable_kind() {
        let error = CanonicalApiError::unrenderable("scene cannot fit".into());
        assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(error.problem.is_unrenderable());
        assert_eq!(error.problem.message, "scene cannot fit");
    }
}
