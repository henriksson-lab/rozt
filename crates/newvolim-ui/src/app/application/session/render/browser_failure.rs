use crate::app::services::http_client::RouteClientError;
use newvolim_protocol::ApiProblem;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BrowserRenderFailureKind {
    Unrenderable,
    Execution,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BrowserRenderFailure {
    kind: BrowserRenderFailureKind,
    message: String,
}

impl BrowserRenderFailure {
    pub(super) fn from_route(error: RouteClientError<ApiProblem>) -> Self {
        match error {
            RouteClientError::Status { problem, .. } if problem.is_unrenderable() => Self {
                kind: BrowserRenderFailureKind::Unrenderable,
                message: problem.message,
            },
            error => Self::execution(error.to_string()),
        }
    }

    pub(super) fn execution(message: impl Into<String>) -> Self {
        Self {
            kind: BrowserRenderFailureKind::Execution,
            message: message.into(),
        }
    }

    pub(super) const fn kind(&self) -> BrowserRenderFailureKind {
        self.kind
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for BrowserRenderFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<String> for BrowserRenderFailure {
    fn from(message: String) -> Self {
        Self::execution(message)
    }
}

impl From<&str> for BrowserRenderFailure {
    fn from(message: &str) -> Self {
        Self::execution(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(problem: ApiProblem) -> RouteClientError<ApiProblem> {
        RouteClientError::Status {
            method: "POST",
            url: "/portable/plan".into(),
            status: 422,
            problem,
        }
    }

    #[test]
    fn only_typed_problem_code_disables_all_renderers() {
        let typed = BrowserRenderFailure::from_route(status(ApiProblem::unrenderable(
            "storage cannot render this volume",
        )));
        assert_eq!(typed.kind(), BrowserRenderFailureKind::Unrenderable);
        assert_eq!(typed.message(), "storage cannot render this volume");

        let misleading_text = BrowserRenderFailure::from_route(status(ApiProblem::new(
            "requestFailed",
            "Cannot render 3D: display text is not a contract",
        )));
        assert_eq!(misleading_text.kind(), BrowserRenderFailureKind::Execution);
    }
}
