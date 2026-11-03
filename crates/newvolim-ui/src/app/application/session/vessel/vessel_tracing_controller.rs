//! Latest-only, workspace-admitted vessel-preview transport.
//! Part of the graph-network tracing feature boundary.

use super::requests::WorkspaceRequestController;
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::feature_store::{FeatureDomainStore, VesselCommand};
use crate::app::services::http_client::post_route_abortable;
use leptos::prelude::GetUntracked;
use leptos::task::spawn_local;

#[derive(Clone, Debug, Eq, PartialEq)]
struct VesselPreviewKey {
    workspace: WorkspaceRequestIdentity,
    generation: u64,
    dataset: String,
    revision: String,
}

#[derive(Clone, Copy)]
pub(super) struct VesselTracingController {
    workspace_requests: WorkspaceRequestController,
    features: FeatureDomainStore,
    shell: SessionShellController,
    requests: RequestAuthority<VesselPreviewKey>,
}

impl VesselTracingController {
    pub(super) fn new(
        workspace_requests: WorkspaceRequestController,
        features: FeatureDomainStore,
        shell: SessionShellController,
    ) -> Self {
        Self {
            workspace_requests,
            features,
            shell,
            requests: RequestAuthority::new(),
        }
    }

    pub(super) fn preview(
        self,
        generation: u64,
        dataset: String,
        revision: String,
        body: newvolim_api_contracts::endpoints::VesselTracingPreviewRequest,
    ) {
        let Some(workspace) = self.workspace_requests.identity() else {
            self.requests.retire();
            return;
        };
        let key = VesselPreviewKey {
            workspace,
            generation,
            dataset,
            revision,
        };
        let ticket = match self.requests.issue(key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::VesselTracingPreview,
        >(
            &key.workspace.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: key.dataset.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let response = match target {
                Ok(target) => post_route_abortable(&target, &body, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            let current = self.features.vessel_trace().get_untracked();
            if !self.workspace_requests.accepts(&key.workspace)
                || !self.requests.accepts(&ticket)
                || current.generation != key.generation
                || current.dataset != key.dataset
                || current.revision != key.revision
            {
                return;
            }
            self.requests.finish(&ticket);
            match response {
                Ok(graph) => {
                    self.features
                        .dispatch_vessel(&VesselCommand::CompletePreview {
                            generation: key.generation,
                            preview: Some(graph),
                        });
                    self.shell
                        .status("Trace preview ready. Inspect all planes, then explicitly Apply.");
                }
                Err(error) => {
                    self.features
                        .dispatch_vessel(&VesselCommand::CompletePreview {
                            generation: key.generation,
                            preview: None,
                        });
                    self.shell.fail(error.to_string());
                }
            }
        });
    }
}
