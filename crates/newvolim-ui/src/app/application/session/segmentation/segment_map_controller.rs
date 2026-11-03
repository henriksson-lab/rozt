//! Revision-guarded segment-map synchronization and mutation workflow.
//! Part of the segmentation feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::LabelContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::feature_store::{FeatureCommand, LayerId, ProofreadCommand};
use crate::app::services::http_client::{get_route, post_route};
use leptos::prelude::{Callable, Callback};
use leptos::task::spawn_local;
use newvolim_protocol::{SegmentMapStatus, SegmentMergeRequest, SegmentUndoRequest};

#[derive(Clone, Copy)]
pub(in crate::app) struct SegmentMapController {
    contexts: LabelContextAuthority,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl SegmentMapController {
    pub(in crate::app) fn new(
        contexts: LabelContextAuthority,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            shell,
        }
    }

    /// Fetch segment-map revisions for all labels, or only visible labels during periodic peer
    /// synchronization. Responses carry the workspace identity that issued them.
    pub(in crate::app) fn refresh(self, visible_only: bool, dispatch: Callback<FeatureCommand>) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let names = self
            .contexts
            .capture()
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| !visible_only || layer.visible)
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        for name in names {
            let target = match crate::transport::annotations::segment_map_target(
                &identity.origin,
                &identity.route_name,
                &name,
            ) {
                Ok(target) => target,
                Err(error) => {
                    self.shell.fail(error.to_string());
                    continue;
                }
            };
            let identity = identity.clone();
            spawn_local(async move {
                if let Ok(status) = get_route(&target).await {
                    self.commit(&identity, &name, status, dispatch);
                }
            });
        }
    }

    /// Admit a response only into the workspace and label generation that issued it. The
    /// callback preserves the shared feature-effect/render invalidation path.
    pub(in crate::app) fn commit(
        self,
        identity: &WorkspaceRequestIdentity,
        name: &str,
        status: SegmentMapStatus,
        dispatch: Callback<FeatureCommand>,
    ) -> bool {
        if !self.requests.accepts(identity) {
            return false;
        }
        let Some(current) = self
            .contexts
            .capture()
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .map(|layer| layer.segment_map.clone())
        else {
            return false;
        };
        if current
            .as_ref()
            .is_some_and(|old| old.revision > status.revision)
        {
            return false;
        }
        if current.as_ref() == Some(&status) {
            return true;
        }
        dispatch.run(FeatureCommand::Proofread(ProofreadCommand::SetSegmentMap {
            layer: LayerId::new(name),
            value: Some(status),
        }));
        true
    }

    pub(in crate::app) fn merge(
        self,
        name: String,
        a: u64,
        b: u64,
        dispatch: Callback<FeatureCommand>,
    ) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let expected_revision = self
            .contexts
            .capture()
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|map| map.revision))
            .unwrap_or(0);
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentMapMerge,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: identity.route_name.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            let request = SegmentMergeRequest {
                expected_revision,
                a,
                b,
            };
            match post_route(&target, &request).await {
                Ok(response) => {
                    self.commit(&identity, &name, response.status, dispatch);
                }
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(format!("merge {a} + {b}: {error}"));
                    self.refresh(false, dispatch);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn undo(self, name: String, dispatch: Callback<FeatureCommand>) {
        let (Some(identity), Some(expected_revision)) = (
            self.requests.identity(),
            self.contexts
                .capture()
                .features()
                .label_layers()
                .get_untracked()
                .iter()
                .find(|layer| layer.summary.name == name)
                .and_then(|layer| layer.segment_map.as_ref().map(|map| map.revision)),
        ) else {
            return;
        };
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentMapUndo,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: identity.route_name.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            match post_route(&target, &SegmentUndoRequest { expected_revision }).await {
                Ok(response) => {
                    self.commit(&identity, &name, response.status, dispatch);
                }
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(format!("undo merge: {error}"));
                    self.refresh(false, dispatch);
                }
                Err(_) => {}
            }
        });
    }
}
