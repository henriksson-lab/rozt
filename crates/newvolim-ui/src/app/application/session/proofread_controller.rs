//! Label-proofreading selection and local tool state.

use super::requests::WorkspaceRequestController;
use super::resources::{AnnotationContextAuthority, LabelContextAuthority};
use super::shell_controller::SessionShellController;
use crate::app::features::labels::proofread::ProofTool;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::LayerId;
use crate::app::services::http_client::{get_route, post_route, RouteClientError};
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::{Callable, GetUntracked, WithUntracked};
use leptos::task::spawn_local;

#[derive(Debug)]
pub(in crate::app) enum ProofreadEditFailure {
    RevisionConflict {
        current_revision: u64,
        message: String,
    },
    Request(RouteClientError<newvolim_protocol::ApiProblem>),
    Contract(String),
    WorkspaceChanged,
}

impl ProofreadEditFailure {
    fn from_request(error: RouteClientError<newvolim_protocol::ApiProblem>) -> Self {
        match error {
            RouteClientError::Status {
                status, problem, ..
            } if status == 409 && problem.is_revision_conflict() => {
                match problem.current_revision {
                    Some(current_revision) => Self::RevisionConflict {
                        current_revision,
                        message: problem.message,
                    },
                    None => Self::Request(RouteClientError::Contract(
                        "revision-conflict response omitted currentRevision".into(),
                    )),
                }
            }
            other => Self::Request(other),
        }
    }

    pub(in crate::app) fn current_revision(&self) -> Option<u64> {
        match self {
            Self::RevisionConflict {
                current_revision, ..
            } => Some(*current_revision),
            _ => None,
        }
    }

    pub(in crate::app) fn message(&self, action: &str) -> String {
        match self {
            Self::RevisionConflict { .. } => {
                format!("{action}: the map was edited elsewhere; refreshed, try again")
            }
            _ => format!("{action} failed: {self}"),
        }
    }
}

impl std::fmt::Display for ProofreadEditFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RevisionConflict { message, .. } => out.write_str(message),
            Self::Request(error) => error.fmt(out),
            Self::Contract(message) => out.write_str(message),
            Self::WorkspaceChanged => out.write_str("workspace changed before edit completed"),
        }
    }
}

macro_rules! post_proofread_edit {
    ($owner:expr, $label:expr, $body:expr, $done:expr, $route:ty) => {{
        let owner = $owner;
        let Some(context) = owner.requests.context() else {
            return;
        };
        let target = crate::transport::core::route_target::<$route>(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: context.dataset().to_owned(),
                label: $label,
            },
            &newvolim_protocol::NoParameters {},
        );
        let body = $body;
        let done = $done;
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route(&target, &body)
                    .await
                    .map_err(ProofreadEditFailure::from_request),
                Err(error) => Err(ProofreadEditFailure::Contract(error)),
            };
            if context.accepts() {
                done.run(result);
            }
        });
    }};
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ProofreadController {
    labels: LabelContextAuthority,
    annotations: AnnotationContextAuthority,
    requests: WorkspaceRequestController,
    _shell: SessionShellController,
}

impl ProofreadController {
    pub(in crate::app) fn new(
        labels: LabelContextAuthority,
        annotations: AnnotationContextAuthority,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            labels,
            annotations,
            requests,
            _shell: shell,
        }
    }

    pub(in crate::app) fn selected_id(self) -> Option<u64> {
        self.layer()?.selected.map(|selection| selection.id)
    }

    pub(in crate::app) fn layer(self) -> Option<LabelUiState> {
        let context = self.labels.capture();
        let wanted = context
            .measurements()
            .proofread()
            .with_untracked(|state| state.target_layer.clone());
        self.pick_layer(
            &context.features().label_layers().get_untracked(),
            wanted.as_ref().map(LayerId::as_str),
        )
    }

    pub(in crate::app) fn pick_layer(
        self,
        layers: &[LabelUiState],
        wanted: Option<&str>,
    ) -> Option<LabelUiState> {
        wanted
            .and_then(|name| layers.iter().find(|layer| layer.summary.name == name))
            .or_else(|| layers.iter().find(|layer| layer.visible))
            .or_else(|| layers.first())
            .cloned()
    }

    pub(in crate::app) fn set_tool(self, tool: Option<ProofTool>) {
        if tool.is_some() {
            let annotations = self.annotations.capture().annotations();
            annotations.dispatch(AnnotationCommand::SelectTool(AnnotationTool::Select));
            annotations.dispatch(AnnotationCommand::ClearDraft);
        }
        self.labels.capture().measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::ToolSelected(tool),
            ),
        );
    }

    pub(in crate::app) fn message(self, message: impl Into<String>) {
        self.labels.capture().measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::MessageFinished(
                    message.into(),
                ),
            ),
        );
    }

    pub(in crate::app) fn revision(self, name: &str) -> u64 {
        self.labels
            .capture()
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|map| map.revision))
            .unwrap_or(0)
    }

    /// Resolve fragment metadata under both workspace and label-content revisions.
    pub(in crate::app) fn resolve_fragment_count(self, layer: LayerId, segment: u64) {
        let stores = self.labels.capture();
        let Some(context) = self.requests.context() else {
            return;
        };
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentInfoRoute,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelSegmentPath {
                dataset: context.dataset().to_owned(),
                label: layer.as_str().to_owned(),
                segment,
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(error) => return self.message(error),
        };
        let revision = stores.features().label_content_revision().get_untracked();
        spawn_local(async move {
            match get_route(&target).await {
                Ok(info)
                    if context.accepts()
                        && stores.features().label_content_revision().get_untracked()
                            == revision
                        && stores
                            .features()
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .any(|candidate| candidate.id() == &layer) =>
                {
                    stores.measurements().apply(
                        crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::FragmentCountResolved {
                                layer,
                                id: info.segment,
                                count: usize::try_from(info.fragment_count).unwrap_or(usize::MAX),
                            },
                        ),
                    );
                }
                Ok(_) => {}
                Err(error) if context.accepts() => {
                    self.message(format!("Fragment count unavailable: {error}"));
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn merge(
        self,
        label: String,
        request: newvolim_protocol::SegmentMergeRequest,
        done: leptos::prelude::UnsyncCallback<
            Result<newvolim_protocol::SegmentMapEditResponse, ProofreadEditFailure>,
        >,
    ) {
        post_proofread_edit!(
            self,
            label,
            request,
            done,
            newvolim_api_contracts::endpoints::SegmentMapMerge
        );
    }

    pub(in crate::app) fn split(
        self,
        label: String,
        request: newvolim_protocol::SegmentSplitRequest,
        done: leptos::prelude::UnsyncCallback<
            Result<newvolim_protocol::SegmentSplitResponse, ProofreadEditFailure>,
        >,
    ) {
        post_proofread_edit!(
            self,
            label,
            request,
            done,
            newvolim_api_contracts::endpoints::SegmentMapSplit
        );
    }

    pub(in crate::app) fn detach(
        self,
        label: String,
        request: newvolim_protocol::SegmentDetachRequest,
        done: leptos::prelude::UnsyncCallback<
            Result<newvolim_protocol::SegmentMapEditResponse, ProofreadEditFailure>,
        >,
    ) {
        post_proofread_edit!(
            self,
            label,
            request,
            done,
            newvolim_api_contracts::endpoints::SegmentMapDetach
        );
    }

    pub(in crate::app) fn history(
        self,
        label: String,
        redo: bool,
        request: newvolim_protocol::SegmentUndoRequest,
        done: leptos::prelude::UnsyncCallback<
            Result<newvolim_protocol::SegmentMapEditResponse, ProofreadEditFailure>,
        >,
    ) {
        if redo {
            post_proofread_edit!(
                self,
                label,
                request,
                done,
                newvolim_api_contracts::endpoints::SegmentMapRedo
            );
        } else {
            post_proofread_edit!(
                self,
                label,
                request,
                done,
                newvolim_api_contracts::endpoints::SegmentMapUndo
            );
        }
    }

    /// Paint a label stroke and resolve the authoritative value at its sampling point under one
    /// workspace admission.  Keeping both requests here prevents a view/session method from
    /// owning an ad-hoc transport lifecycle.
    pub(in crate::app) fn paint(
        self,
        label: String,
        request: newvolim_protocol::LabelPaintRequest,
        done: leptos::prelude::UnsyncCallback<
            Result<
                (
                    newvolim_protocol::LabelPaintResponse,
                    Option<newvolim_protocol::LabelInspection>,
                ),
                ProofreadEditFailure,
            >,
        >,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let path = newvolim_api_contracts::endpoints::DatasetLabelPath {
            dataset: context.dataset().to_owned(),
            label,
        };
        let paint = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LabelsPaint,
        >(context.origin(), &path, &newvolim_protocol::NoParameters {});
        spawn_local(async move {
            let result = async {
                let paint = paint.map_err(ProofreadEditFailure::Contract)?;
                let response = post_route(&paint, &request)
                    .await
                    .map_err(ProofreadEditFailure::from_request)?;
                if !context.accepts() {
                    return Err(ProofreadEditFailure::WorkspaceChanged);
                }
                let inspect = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::LabelsValue,
                >(
                    context.origin(),
                    &path,
                    &newvolim_api_contracts::endpoints::LabelValueQuery {
                        x: request.sample_xyz[0],
                        y: request.sample_xyz[1],
                        z: request.sample_xyz[2],
                        t: request.timepoint,
                    },
                )?;
                let value = get_route(&inspect).await.ok();
                Ok((response, value))
            }
            .await;
            if context.accepts() {
                done.run(result);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_problem(
        code: &str,
        current_revision: Option<u64>,
    ) -> RouteClientError<newvolim_protocol::ApiProblem> {
        RouteClientError::Status {
            method: "POST",
            url: "/proofread".into(),
            status: 409,
            problem: newvolim_protocol::ApiProblem {
                code: code.into(),
                message: "conflict".into(),
                details: None,
                current_revision,
            },
        }
    }

    #[test]
    fn only_typed_revision_conflict_requests_refresh() {
        let revision = ProofreadEditFailure::from_request(status_problem(
            newvolim_protocol::REVISION_CONFLICT_PROBLEM_CODE,
            Some(23),
        ));
        assert_eq!(revision.current_revision(), Some(23));

        let unrelated = ProofreadEditFailure::from_request(status_problem("conflict", None));
        assert_eq!(unrelated.current_revision(), None);
        assert!(matches!(unrelated, ProofreadEditFailure::Request(_)));
    }

    #[test]
    fn malformed_revision_conflict_is_not_retryable() {
        let failure = ProofreadEditFailure::from_request(status_problem(
            newvolim_protocol::REVISION_CONFLICT_PROBLEM_CODE,
            None,
        ));
        assert_eq!(failure.current_revision(), None);
        assert!(matches!(failure, ProofreadEditFailure::Request(_)));
    }
}
