#[derive(Debug)]
pub(super) enum AnnotationError {
    BadRequest(String),
    Conflict(String),
    NotFound(String),
    Unprocessable(String),
    Internal(String),
}

impl AnnotationError {
    pub(super) fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub(super) fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub(super) fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    pub(super) fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::Conflict(message)
            | Self::NotFound(message)
            | Self::Unprocessable(message)
            | Self::Internal(message) => message,
        }
    }
}
