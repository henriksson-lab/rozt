//! Transport-independent SAM application errors.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SamErrorKind {
    BadRequest,
    NotFound,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct SamError {
    kind: SamErrorKind,
    message: String,
}

impl SamError {
    pub(crate) fn new(kind: SamErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(SamErrorKind::BadRequest, message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(SamErrorKind::NotFound, message)
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(SamErrorKind::Conflict, message)
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(SamErrorKind::Internal, message)
    }

    pub(crate) fn kind(&self) -> SamErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<(SamErrorKind, String)> for SamError {
    fn from((kind, message): (SamErrorKind, String)) -> Self {
        Self::new(kind, message)
    }
}
