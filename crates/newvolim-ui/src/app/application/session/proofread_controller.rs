//! Label-proofreading selection and local tool state.

use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::app::features::labels::proofread::ProofTool;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::LayerId;
use crate::app::services::http_client::{get_route, post_route};
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::{Callable, GetUntracked, WithUntracked};
use leptos::task::spawn_local;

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
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if context.accepts() {
                done.run(result);
            }
        });
    }};
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ProofreadController {
    resources: SessionResources,
    requests: WorkspaceRequestController,
    _shell: SessionShellController,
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
            _shell: shell,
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
            Result<newvolim_protocol::SegmentMapEditResponse, String>,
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
            Result<newvolim_protocol::SegmentSplitResponse, String>,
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
            Result<newvolim_protocol::SegmentMapEditResponse, String>,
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
            Result<newvolim_protocol::SegmentMapEditResponse, String>,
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
                String,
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
                let paint = paint?;
                let response = post_route(&paint, &request)
                    .await
                    .map_err(|error| error.to_string())?;
                if !context.accepts() {
                    return Err("workspace changed before paint completed".into());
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
