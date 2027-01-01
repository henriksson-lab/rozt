//! Typed failures shared by feature mutation stores and HTTP application adapters.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FeatureMutationErrorKind {
    Invalid,
    Conflict,
}

#[derive(Debug)]
pub(crate) struct FeatureMutationError {
    kind: FeatureMutationErrorKind,
    message: String,
    current_revision: Option<u64>,
}

impl FeatureMutationError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: FeatureMutationErrorKind::Invalid,
            message: message.into(),
            current_revision: None,
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: FeatureMutationErrorKind::Conflict,
            message: message.into(),
            current_revision: None,
        }
    }

    pub(crate) fn revision_conflict(expected_revision: u64, current_revision: u64) -> Self {
        Self {
            kind: FeatureMutationErrorKind::Conflict,
            message: format!(
                "revision conflict: expected {expected_revision}, current {current_revision}"
            ),
            current_revision: Some(current_revision),
        }
    }

    pub(crate) fn kind(&self) -> FeatureMutationErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }

    pub(crate) fn current_revision(&self) -> Option<u64> {
        self.current_revision
    }
}

impl From<String> for FeatureMutationError {
    fn from(message: String) -> Self {
        Self::invalid(message)
    }
}

impl From<&'static str> for FeatureMutationError {
    fn from(message: &'static str) -> Self {
        Self::invalid(message)
    }
}

impl std::fmt::Display for FeatureMutationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message)
    }
}
