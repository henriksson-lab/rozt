//! Dataset-scoped segmentation trash transport and admission.

use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::app::services::feature_store::FeatureDomainCommand;
use crate::app::services::http_client::{delete_route, get_route, post_route};
use leptos::prelude::{Callable, Callback, GetUntracked};
use leptos::task::spawn_local;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum SegmentationTrashEffect {
    CloseGate,
    RefreshFeatures,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct SegmentationTrashController {
    resources: SessionResources,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl SegmentationTrashController {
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

    pub(in crate::app) fn contents_description(self, name: &str) -> String {
        self.resources
            .features()
            .segmentations()
            .get_untracked()
            .into_iter()
            .find(|segmentation| segmentation.name == name)
            .map(|segmentation| {
                let mut groups = Vec::new();
                if let Some(label) = segmentation.label {
                    groups.push(format!("labels/{label}"));
                }
                if let Some(objects) = segmentation.objects {
                    groups.push(format!("tables/{objects} (including review state)"));
                }
                groups.join(" and ")
            })
            .filter(|groups| !groups.is_empty())
            .unwrap_or_else(|| "its label, object, and review groups".into())
    }

    pub(in crate::app) fn trash(self, name: String, effects: Callback<SegmentationTrashEffect>) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentationsTrash,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetSegmentationPath {
                dataset: identity.route_name.clone(),
                name: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(_) => {
                    if self
                        .resources
                        .measurements()
                        .gate_editor()
                        .get_untracked()
                        .is_some_and(|editor| editor.object_name == name)
                    {
                        effects.run(SegmentationTrashEffect::CloseGate);
                    }
                    effects.run(SegmentationTrashEffect::RefreshFeatures);
                    self.refresh();
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
        });
    }

    pub(in crate::app) fn refresh(self) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentationsTrashList,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: identity.route_name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let features = self.resources.features();
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(entries) => {
                    features.dispatch_domain(FeatureDomainCommand::LoadSegmentationTrash(entries));
                }
                Err(error) => self.shell.fail(format!("segmentation trash: {error}")),
            }
        });
    }

    pub(in crate::app) fn restore(self, id: String, effects: Callback<SegmentationTrashEffect>) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentationsRestore,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetItemPath {
                dataset: identity.route_name.clone(),
                id,
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            };
            if !self.requests.accepts(&identity) {
                return;
            }
            match result {
                Ok(_) => {
                    effects.run(SegmentationTrashEffect::RefreshFeatures);
                    self.refresh();
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
        });
    }
}
