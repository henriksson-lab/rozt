//! Revision-guarded label and object review synchronization.
//! Part of the annotation feature boundary.

use super::gating::GateController;
use super::requests::WorkspaceRequestController;
use super::resources::LabelContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::services::feature_store::{
    FeatureCommand, LayerId, ObjectCommand, ProofreadCommand,
};
use crate::app::services::http_client::{get_route, patch_route, post_route};
use crate::app::services::measurement_store::MeasurementCommand;
use leptos::prelude::{window, Callable, Callback, GetUntracked};
use leptos::task::spawn_local;
use newvolim_protocol::{
    GateEvaluateRequest, GateReviewMutation, GateReviewOperation, ReviewMutation, ReviewOperation,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReviewSync {
    layer: LayerId,
    content_revision: u64,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ReviewController {
    contexts: LabelContextAuthority,
    requests: WorkspaceRequestController,
    gates: GateController,
    shell: SessionShellController,
}

impl ReviewController {
    pub(in crate::app) fn new(
        contexts: LabelContextAuthority,
        requests: WorkspaceRequestController,
        gates: GateController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            gates,
            shell,
        }
    }

    pub(in crate::app) fn refresh_objects(
        self,
        dispatch: Callback<FeatureCommand>,
        reload: Callback<String>,
    ) {
        let stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        for name in stores
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .map(|layer| layer.summary.name)
        {
            let sync = ReviewSync {
                layer: LayerId::new(name.clone()),
                content_revision: stores
                    .measurements()
                    .object_content_revision()
                    .get_untracked(),
            };
            let target = match crate::transport::annotations::object_review_target(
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
            let request_stores = stores.clone();
            spawn_local(async move {
                match get_route(&target).await {
                    Ok(review) if self.requests.accepts(&identity) => {
                        let current = request_stores.measurements();
                        if current.object_content_revision().get_untracked()
                            != sync.content_revision
                            || !current
                                .object_layers()
                                .get_untracked()
                                .iter()
                                .any(|layer| layer.id() == &sync.layer)
                        {
                            return;
                        }
                        let changed = current
                            .object_layers()
                            .get_untracked()
                            .iter()
                            .find(|layer| layer.summary.name == name)
                            .is_some_and(|layer| {
                                layer
                                    .review
                                    .as_ref()
                                    .is_none_or(|old| old.revision < review.revision)
                            });
                        if changed {
                            dispatch.run(FeatureCommand::Object(ObjectCommand::SetReview {
                                layer: LayerId::new(name.clone()),
                                value: Some(review),
                            }));
                            reload.run(name);
                        }
                    }
                    Ok(_) => {}
                    Err(error) if self.requests.accepts(&identity) => {
                        self.shell.fail(format!("object review: {error}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn refresh_labels(self, dispatch: Callback<FeatureCommand>) {
        let stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let labels = stores
            .features()
            .segmentations()
            .get_untracked()
            .into_iter()
            .filter(|result| result.objects.is_none())
            .filter_map(|result| result.label)
            .collect::<Vec<_>>();
        for name in labels {
            let sync = ReviewSync {
                layer: LayerId::new(name.clone()),
                content_revision: stores
                    .features()
                    .label_content_revision()
                    .get_untracked()
                    .value(),
            };
            let target = match crate::transport::annotations::label_review_target(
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
            let request_stores = stores.clone();
            spawn_local(async move {
                match get_route(&target).await {
                    Ok(review) if self.requests.accepts(&identity) => {
                        let features = request_stores.features();
                        if features.label_content_revision().get_untracked().value()
                            != sync.content_revision
                            || !features
                                .label_layers()
                                .get_untracked()
                                .iter()
                                .any(|layer| layer.id() == &sync.layer)
                        {
                            return;
                        }
                        let changed = features
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .find(|layer| layer.summary.name == name)
                            .is_some_and(|layer| {
                                layer
                                    .review
                                    .as_ref()
                                    .is_none_or(|old| old.revision < review.revision)
                            });
                        if changed {
                            dispatch.run(FeatureCommand::Proofread(ProofreadCommand::SetReview {
                                layer: LayerId::new(name),
                                value: Some(review),
                            }));
                        }
                    }
                    Ok(_) => {}
                    Err(error) if self.requests.accepts(&identity) => {
                        self.shell.fail(format!("label review: {error}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn mutate_label(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
        dispatch: Callback<FeatureCommand>,
    ) {
        let stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(layer) = stores
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review else {
            return;
        };
        let timepoint = stores.workspace().timepoint.get_untracked();
        let entities = layer
            .summary
            .identity_graph
            .as_ref()
            .and_then(|graph| {
                let domain = graph.default_display_domain.clone();
                let scope = graph.domains.get(&domain)?.scope;
                Some(
                    ids.iter()
                        .copied()
                        .map(|local_id| crate::label_map_compat::EntityKey {
                            domain: domain.clone(),
                            id: match scope {
                                crate::label_map_compat::IdScope::Dataset => {
                                    crate::label_map_compat::ScopedId::dataset(local_id)
                                }
                                crate::label_map_compat::IdScope::Timepoint => {
                                    crate::label_map_compat::ScopedId::at_time(timepoint, local_id)
                                }
                            },
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LabelsReviewEdit,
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
            match patch_route(
                &target,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.requests.accepts(&identity) => {
                    dispatch.run(FeatureCommand::Proofread(ProofreadCommand::SetReview {
                        layer: LayerId::new(name),
                        value: Some(updated),
                    }));
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string());
                    self.refresh_labels(dispatch);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn mutate_object(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
        dispatch: Callback<FeatureCommand>,
        reload: Callback<String>,
    ) {
        let stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(layer) = stores
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review else {
            return;
        };
        let entities = layer
            .summary
            .identity_domain
            .as_ref()
            .map(|domain| {
                ids.iter()
                    .copied()
                    .map(|local_id| crate::label_map_compat::EntityKey {
                        domain: domain.clone(),
                        id: crate::label_map_compat::ScopedId::dataset(local_id),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let deleted_id = (operation == ReviewOperation::Delete)
            .then(|| ids.first().copied())
            .flatten();
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ObjectsReviewEdit,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset: identity.route_name.clone(),
                objects: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            match patch_route(
                &target,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.requests.accepts(&identity) => {
                    dispatch.run(FeatureCommand::Object(ObjectCommand::SetReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(updated),
                    }));
                    dispatch.run(FeatureCommand::Object(ObjectCommand::SetSelection {
                        layer: LayerId::new(name.clone()),
                        value: None,
                    }));
                    reload.run(name.clone());
                    if let Some(object_id) = deleted_id {
                        stores
                            .measurements()
                            .apply(MeasurementCommand::ReviewUndoOffered {
                                layer: name,
                                object_id,
                            });
                    } else if operation == ReviewOperation::Restore {
                        stores
                            .measurements()
                            .apply(MeasurementCommand::ReviewUndoDismissed);
                    }
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string());
                    self.refresh_objects(dispatch, reload);
                    reload.run(name);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn apply_gate(
        self,
        operation: GateReviewOperation,
        dispatch: Callback<FeatureCommand>,
        reload: Callback<String>,
    ) {
        let stores = self.contexts.capture();
        let (Some(identity), Some(editor)) = (
            self.requests.identity(),
            stores.measurements().gate_editor().get_untracked(),
        ) else {
            return;
        };
        let Some(review) = stores
            .measurements()
            .object_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == editor.object_name)
            .and_then(|layer| layer.review.clone())
        else {
            return;
        };
        let name = editor.object_name;
        let path = newvolim_api_contracts::endpoints::DatasetObjectsPath {
            dataset: identity.route_name.clone(),
            objects: name.clone(),
        };
        let empty = newvolim_protocol::NoParameters {};
        let evaluate_target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ObjectGateEvaluate,
        >(identity.origin.as_str(), &path, &empty)
        {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        let review_target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::ObjectReviewFromGate,
        >(identity.origin.as_str(), &path, &empty)
        {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            let evaluated = match post_route(
                &evaluate_target,
                &GateEvaluateRequest { gate: editor.gate },
            )
            .await
            {
                Ok(evaluated) if self.requests.accepts(&identity) => evaluated,
                Ok(_) => return,
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string());
                    return;
                }
                Err(_) => return,
            };
            if evaluated.review_revision != review.revision {
                self.shell
                    .fail("Review state changed while evaluating the gate; try again.");
                self.refresh_objects(dispatch, reload);
                return;
            }
            let changed = evaluated.changed_if_replaced;
            if operation == GateReviewOperation::Replace
                && changed >= 1_000
                && !window()
                    .confirm_with_message(&format!(
                        "Replace the toggled population with {} gated objects? This changes at least {changed} objects.",
                        evaluated.matching
                    ))
                    .unwrap_or(false)
            {
                return;
            }
            match post_route(
                &review_target,
                &GateReviewMutation {
                    expected_revision: review.revision,
                    gate: None,
                    gate_token: Some(evaluated.gate_token),
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.requests.accepts(&identity) => {
                    dispatch.run(FeatureCommand::Object(ObjectCommand::SetReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(updated),
                    }));
                    reload.run(name);
                    self.gates.request_plot();
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string());
                    self.refresh_objects(dispatch, reload);
                    reload.run(name);
                }
                Err(_) => {}
            }
        });
    }
}
