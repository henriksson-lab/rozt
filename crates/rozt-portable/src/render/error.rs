//! Typed portable-render failures.
//!
//! Render control flow must never depend on a human-readable message. Messages remain stable for
//! HTTP, desktop and test fixtures, while retry/fallback decisions use the exhaustive kind.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortableRenderFailureKind {
    Invalid,
    Unrenderable,
    ResourceBound,
    Unavailable,
    Internal,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortableRenderFailure {
    kind: PortableRenderFailureKind,
    message: String,
}

impl PortableRenderFailure {
    pub fn new(kind: PortableRenderFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(PortableRenderFailureKind::Internal, message)
    }

    pub fn unrenderable(message: impl Into<String>) -> Self {
        Self::new(PortableRenderFailureKind::Unrenderable, message)
    }

    pub fn resource_bound(message: impl Into<String>) -> Self {
        Self::new(PortableRenderFailureKind::ResourceBound, message)
    }

    pub const fn kind(&self) -> PortableRenderFailureKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub const fn is_resource_bound(&self) -> bool {
        matches!(self.kind, PortableRenderFailureKind::ResourceBound)
    }
}

impl std::fmt::Display for PortableRenderFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PortableRenderFailure {}

impl From<String> for PortableRenderFailure {
    fn from(message: String) -> Self {
        Self::internal(message)
    }
}

impl From<&str> for PortableRenderFailure {
    fn from(message: &str) -> Self {
        Self::internal(message)
    }
}

impl From<PortableRenderFailure> for String {
    fn from(error: PortableRenderFailure) -> Self {
        error.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_semantics_do_not_depend_on_message_text() {
        let retry = PortableRenderFailure::resource_bound("arbitrary stable public fixture");
        let fatal = PortableRenderFailure::internal(
            "demand-driven scene exceeds the portable page bound: misleading text",
        );
        assert!(retry.is_resource_bound());
        assert!(!fatal.is_resource_bound());
        assert_eq!(retry.to_string(), "arbitrary stable public fixture");
    }
}
