//! Object inspection and export transport with dataset/revision admission.

use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::app::services::feature_store::LayerId;
use crate::app::services::http_client::{download_bytes, get_route, post_route_bytes};
use leptos::prelude::{Callable, Callback, GetUntracked};
use leptos::task::spawn_local;
use newvolim_protocol::{ExportPopulation, ExportRequest};

enum ObjectLookupTarget {
    Id(crate::transport::core::RouteTarget<newvolim_api_contracts::endpoints::ObjectsItem>),
    Row(crate::transport::core::RouteTarget<newvolim_api_contracts::endpoints::ObjectsRow>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum ObjectLookupRequest {
    Id(u64),
    Row(usize),
}

pub(in crate::app) struct ObjectLookupCompletion {
    pub(in crate::app) name: String,
    pub(in crate::app) item: serde_json::Value,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ObjectInteractionController {
    resources: SessionResources,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl ObjectInteractionController {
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

    pub(in crate::app) fn inspect(
        self,
        name: String,
        request: ObjectLookupRequest,
        completed: Callback<ObjectLookupCompletion>,
    ) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let layer_id = LayerId::new(name.clone());
        let content_revision = self
            .resources
            .measurements()
            .object_content_revision()
            .get_untracked();
        let target = match request {
            ObjectLookupRequest::Id(id) => crate::transport::annotations::object_item_target(
                &identity.origin,
                &identity.route_name,
                &name,
                id,
            )
            .map(ObjectLookupTarget::Id),
            ObjectLookupRequest::Row(row) => crate::transport::annotations::object_row_target(
                &identity.origin,
                &identity.route_name,
                &name,
                row,
            )
            .map(ObjectLookupTarget::Row),
        };
        let target = match target {
            Ok(target) => target,
            Err(message) => return self.shell.fail(message.to_string()),
        };
        spawn_local(async move {
            let result = match target {
                ObjectLookupTarget::Id(target) => get_route(&target).await,
                ObjectLookupTarget::Row(target) => get_route(&target).await,
            };
            match result {
                Ok(item)
                    if self.requests.accepts(&identity)
                        && self
                            .resources
                            .measurements()
                            .object_content_revision()
                            .get_untracked()
                            == content_revision
                        && self
                            .resources
                            .measurements()
                            .object_layers()
                            .get_untracked()
                            .iter()
                            .any(|layer| layer.id() == &layer_id) =>
                {
                    completed.run(ObjectLookupCompletion { name, item });
                }
                Ok(_) => {}
                Err(message) if self.requests.accepts(&identity) => {
                    self.shell.fail(format!("object inspection: {message}"));
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn export(self, name: String, population: ExportPopulation) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let gate = (matches!(population, ExportPopulation::Gated))
            .then(|| self.resources.measurements().gate_editor().get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        if matches!(population, ExportPopulation::Gated) && gate.is_none() {
            self.shell
                .fail("Open a gate for this segmentation before exporting gated objects.");
            return;
        }
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ObjectExport,
        >(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset: identity.route_name.clone(),
                objects: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_bytes(&target, &ExportRequest { population, gate }).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(bytes) if self.requests.accepts(&identity) => {
                    if let Err(message) = download_bytes(&bytes, &format!("{name}-objects.csv")) {
                        self.shell.fail(message.to_string());
                    }
                }
                Ok(_) => {}
                Err(message) if self.requests.accepts(&identity) => {
                    self.shell.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }
}
