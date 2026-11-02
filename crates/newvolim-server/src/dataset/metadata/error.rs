//! Typed dataset-metadata application errors.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DatasetMetadataErrorKind {
    Invalid,
    Conflict,
    NotFound,
    Internal,
}

#[derive(Debug)]
pub(super) struct DatasetMetadataError {
    pub(super) kind: DatasetMetadataErrorKind,
    pub(super) message: String,
}

impl DatasetMetadataError {
    pub(super) fn new(kind: DatasetMetadataErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::new(DatasetMetadataErrorKind::Invalid, message)
    }

    pub(super) fn internal(message: impl Into<String>) -> Self {
        Self::new(DatasetMetadataErrorKind::Internal, message)
    }
}
