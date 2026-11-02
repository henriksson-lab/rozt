//! Label-proofreading selection and local tool state.

use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::app::features::labels::proofread::ProofTool;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::LayerId;
use crate::app::services::http_client::get_route;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::{GetUntracked, WithUntracked};
use leptos::task::spawn_local;

#[derive(Clone, Copy)]
pub(in crate::app) struct ProofreadController {
    resources: SessionResources,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl ProofreadController {
    pub(in crate::app) fn new(
        resources: SessionResources,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            resources,
            requests,
            shell,
        }
    }

    pub(in crate::app) fn selected_id(self) -> Option<u64> {
        self.layer()?.selected.map(|selection| selection.id)
    }

    pub(in crate::app) fn layer(self) -> Option<LabelUiState> {
        let wanted = self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|state| state.target_layer.clone());
        self.pick_layer(
            &self.resources.features().label_layers().get_untracked(),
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
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::Select));
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
        }
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::ToolSelected(tool),
            ),
        );
    }

    pub(in crate::app) fn message(self, message: impl Into<String>) {
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::MessageFinished(
                    message.into(),
                ),
            ),
        );
    }

    pub(in crate::app) fn revision(self, name: &str) -> u64 {
        self.resources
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
        let revision = self
            .resources
            .features()
            .label_content_revision()
            .get_untracked();
        spawn_local(async move {
            match get_route(&target).await {
                Ok(info)
                    if context.accepts()
                        && self
                            .resources
                            .features()
                            .label_content_revision()
                            .get_untracked()
                            == revision
                        && self
                            .resources
                            .features()
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .any(|candidate| candidate.id() == &layer) =>
                {
                    self.resources.measurements().apply(
                        crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::FragmentCountResolved {
                                layer,
                                id: info.segment,
                                count: info.fragment_count,
                            },
                        ),
                    );
                }
                Ok(_) => {}
                Err(error) if context.accepts() => {
                    self.message(format!("Fragment count unavailable: {error}"));
                    self.shell.clear_error();
                }
                Err(_) => {}
            }
        });
    }
}
