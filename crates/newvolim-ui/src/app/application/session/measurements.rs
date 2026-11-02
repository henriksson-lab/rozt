//! Measurement and gating feature operations.
use super::Session;
use crate::api::{self as api, OrthogonalPlane as Plane};
use crate::api::{
    default_size_column, ExportPopulation, ExportRequest, GateDefinition, GateEvaluateRequest,
    GatePlotKind, GatePlotRequest, GateReviewMutation, GateReviewOperation, LabelInspection,
    PaneTrails, PerPlane, ReviewMutation, ReviewOperation, SegmentMapStatus, SegmentMergeRequest,
    SegmentUndoRequest,
};
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::features::labels::proofread::ProofContext;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::features::measurements::gating_state::gateable_columns;
use crate::app::features::measurements::object_ui_state::{selected_object_id, ObjectUiState};
use crate::app::features::measurements::object_ui_state::{typed_object_record, ObjectContextMenu};
use crate::app::features::measurements::ui_state::MeasurementUiState;
use crate::app::services::feature_store::{
    FeatureCommand, FeatureDomainCommand, Label3dMode, LayerId,
};
use crate::app::services::http_client::{
    delete_route, download_bytes, get_route, patch_route, post_route, post_route_abortable,
    post_route_bytes,
};
use crate::app::view::raw_plane_components::label_supports_plane;
use crate::label_presentation::MergePick;
use crate::measurement_gate::{GateEditorState, MeasurementLut, ObjectDisplayMode};
use crate::overlay_colors::assign_distinct_colors;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::workspace_presentation::ViewMode;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::HashMap;

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReviewSync {
    layer: LayerId,
    content_revision: u64,
}

impl Session {
    pub(in crate::app) fn refresh_features(self) {
        let labels_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Labels,
            ));
        let measurements_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Measurements,
            ));
        let tracking_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Tracking,
            ));
        if !labels_enabled && !measurements_enabled && !tracking_enabled {
            return;
        }
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(resource_token) = self.resources.begin_request("features") else {
            return;
        };
        let target =
            match api::features_target(&request_identity.origin, &request_identity.route_name) {
                Ok(target) => target,
                Err(message) => return self.fail(message.to_string()),
            };
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::FeatureLoadStarted);
        self.update_busy();
        spawn_local(async move {
            match get_route(&target).await {
                Ok(mut manifest) => {
                    if !self.accepts_workspace_metadata(&request_identity)
                        || !self.accepts_workspace_resource(
                            &request_identity,
                            "features",
                            resource_token,
                        )
                    {
                        return;
                    }
                    if !labels_enabled {
                        manifest.labels.clear();
                    }
                    if !measurements_enabled {
                        manifest.objects.clear();
                        manifest.tables.clear();
                    }
                    if !tracking_enabled {
                        manifest.tracking.clear();
                    }
                    self.resources.features().dispatch_domain(
                        FeatureDomainCommand::DiscoverSegmentations(manifest.segmentations.clone()),
                    );
                    let tracking = manifest.tracking.clone();
                    self.set_tracking_isolation(false);
                    self.resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::DiscoverTracking(tracking.clone()));
                    self.resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::TrackingStateReset);
                    self.resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::LoadLineageOverview(Vec::new()));
                    self.resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::TrailsLoaded(PerPlane::from_fn(
                            |_| PaneTrails::default(),
                        )));
                    // Feature discovery can be refreshed while the user is working (for example
                    // when a job publishes output). Reconcile metadata by stable layer name;
                    // replacing the vector used to erase visibility, selection and 3D highlight
                    // a few seconds after the user changed them.
                    let mut previous = self
                        .resources
                        .features()
                        .label_layers()
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    let labels_changed = previous.len() != manifest.labels.len()
                        || manifest.labels.iter().any(|summary| {
                            previous
                                .get(&summary.name)
                                .is_none_or(|layer| layer.summary != *summary)
                        });
                    self.resources.features().dispatch_domain(
                        FeatureDomainCommand::ReconcileLabels(
                            manifest
                                .labels
                                .into_iter()
                                .map(|summary| {
                                    if let Some(mut layer) = previous.remove(&summary.name) {
                                        layer.replace_manifest(summary);
                                        layer
                                    } else {
                                        LabelUiState {
                                            id: LayerId::new(summary.name.clone()),
                                            summary,
                                            selected: None,
                                            additional_selected: Vec::new(),
                                            review: None,
                                            segment_map: None,
                                            merge_pick: None,
                                            expanded: false,
                                            // Labels can be much larger than the image tiles. List
                                            // them initially, but load pixels only after enabling one.
                                            visible: false,
                                            opacity: 0.65,
                                            color_domain: None,
                                            outline: false,
                                            hover_outline: false,
                                            show_fragments: false,
                                            isolate: false,
                                            all_3d: Label3dMode::Hidden,
                                            selected_3d: Label3dMode::Filled { shaded: true },
                                            selected_3d_color: None,
                                            toggled_only: false,
                                        }
                                    }
                                })
                                .collect(),
                        ),
                    );
                    if labels_changed {
                        self.resources
                            .features()
                            .dispatch_domain(FeatureDomainCommand::LabelPixelsChanged);
                    }
                    let object_colors = assign_distinct_colors(
                        manifest.objects.iter().map(|summary| summary.name.as_str()),
                        self.resources
                            .workspace()
                            .layers
                            .get_untracked()
                            .into_iter()
                            .flat_map(|layer| layer.channels)
                            .map(|channel| channel.color_srgb),
                    );
                    let mut previous_objects = self
                        .resources
                        .measurements()
                        .object_layers()
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    let objects_changed = previous_objects.len() != manifest.objects.len()
                        || manifest.objects.iter().any(|summary| {
                            previous_objects
                                .get(&summary.name)
                                .is_none_or(|layer| layer.summary != *summary)
                        });
                    let object_layers = manifest
                        .objects
                        .into_iter()
                        .map(|summary| {
                            if let Some(mut layer) = previous_objects.remove(&summary.name) {
                                let old_filters = layer
                                    .summary
                                    .columns
                                    .iter()
                                    .zip(layer.filters.iter().copied())
                                    .map(|(column, filter)| (column.name.clone(), filter))
                                    .collect::<HashMap<_, _>>();
                                layer.filters = summary
                                    .columns
                                    .iter()
                                    .map(|column| old_filters.get(&column.name).copied().flatten())
                                    .collect();
                                layer.replace_manifest(summary);
                                return layer;
                            }
                            let filters = vec![None; summary.columns.len()];
                            let size_by = default_size_column(&summary);
                            let color = object_colors[&summary.name];
                            // A detections table is coloured by track, in the colours of
                            // its track-label layer.
                            let track_column = tracking
                                .iter()
                                .find(|set| set.detections == summary.name)
                                .and_then(|set| {
                                    summary
                                        .columns
                                        .iter()
                                        .position(|column| column.name == set.track_column)
                                });
                            ObjectUiState {
                                id: LayerId::new(summary.name.clone()),
                                summary,
                                plane_points: PerPlane::from_fn(|_| Vec::new()),
                                plane_totals: PerPlane::from_fn(|_| 0),
                                plane_too_dense: PerPlane::from_fn(|_| false),
                                plane_decimated: PerPlane::from_fn(|_| false),
                                selected: None,
                                review: None,
                                color,
                                expanded: false,
                                visible: false,
                                opacity: 0.9,
                                size: 7.0,
                                slab: 8.0,
                                color_by: track_column,
                                categorical: track_column.is_some(),
                                size_by,
                                filters,
                                isolate_selected_3d: false,
                                display_mode: ObjectDisplayMode::All,
                            }
                        })
                        .collect();
                    let mut previous_tables = self
                        .resources
                        .measurements()
                        .measurement_tables()
                        .get_untracked()
                        .into_iter()
                        .map(|table| (table.summary.name.clone(), table))
                        .collect::<HashMap<_, _>>();
                    let measurement_tables = manifest
                        .tables
                        .into_iter()
                        .map(|summary| {
                            if let Some(mut table) = previous_tables.remove(&summary.name) {
                                table.summary = summary;
                                table
                            } else {
                                MeasurementUiState {
                                    summary,
                                    expanded: false,
                                    color_by: None,
                                    filter: None,
                                }
                            }
                        })
                        .collect();
                    self.resources.measurements().apply(
                        crate::app::MeasurementCommand::ObjectsDiscovered {
                            layers: object_layers,
                            tables: measurement_tables,
                            changed: objects_changed,
                        },
                    );
                    self.resources
                        .measurements()
                        .apply(crate::app::MeasurementCommand::FeatureGenerationChanged);
                    if measurements_enabled {
                        self.refresh_object_reviews();
                    }
                    if labels_enabled {
                        self.refresh_label_reviews();
                        self.refresh_segment_maps(false);
                        self.refresh_segmentation_trash();
                    }
                    request_animation_frame(move || {
                        if self.accepts_workspace_metadata(&request_identity)
                            && self.accepts_workspace_resource(
                                &request_identity,
                                "features",
                                resource_token,
                            )
                        {
                            self.resources
                                .measurements()
                                .apply(crate::app::MeasurementCommand::FeatureLoadFinished);
                            self.update_busy();
                            self.try_apply_pending_shared_view();
                        }
                    });
                }
                Err(message) => {
                    if self.accepts_workspace_metadata(&request_identity)
                        && self.accepts_workspace_resource(
                            &request_identity,
                            "features",
                            resource_token,
                        )
                    {
                        self.resources
                            .measurements()
                            .apply(crate::app::MeasurementCommand::FeatureLoadFinished);
                        self.update_busy();
                        self.fail(format!("feature layers: {message}"));
                    }
                }
            }
        });
    }

    pub(in crate::app) fn refresh_object_reviews(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        for name in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .map(|layer| layer.summary.name)
        {
            let sync = ReviewSync {
                layer: LayerId::new(name.clone()),
                content_revision: self
                    .resources
                    .measurements()
                    .object_content_revision()
                    .get_untracked(),
            };
            let target = match api::object_review_target(&origin, &dataset, &name) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    continue;
                }
            };
            let identity = identity.clone();
            spawn_local(async move {
                match get_route(&target).await {
                    Ok(review) if self.accepts_workspace_request(&identity) => {
                        if self
                            .resources
                            .measurements()
                            .object_content_revision()
                            .get_untracked()
                            != sync.content_revision
                            || !self
                                .resources
                                .measurements()
                                .object_layers()
                                .get_untracked()
                                .iter()
                                .any(|layer| layer.id() == &sync.layer)
                        {
                            return;
                        }
                        let changed = self
                            .resources
                            .measurements()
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
                        if !changed {
                            return;
                        }
                        self.dispatch_feature(FeatureCommand::SetObjectReview {
                            layer: LayerId::new(name.clone()),
                            value: Some(review),
                        });
                        self.reload_object_layer(name.clone());
                    }
                    Ok(_) => {}
                    Err(message) if self.accepts_workspace_request(&identity) => {
                        self.fail(format!("object review: {message}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn refresh_label_reviews(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let labels = self
            .resources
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
                content_revision: self
                    .resources
                    .features()
                    .label_content_revision()
                    .get_untracked()
                    .value(),
            };
            let target = match api::label_review_target(&origin, &dataset, &name) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    continue;
                }
            };
            let identity = identity.clone();
            spawn_local(async move {
                if let Ok(review) = get_route(&target).await {
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    if self
                        .resources
                        .features()
                        .label_content_revision()
                        .get_untracked()
                        .value()
                        != sync.content_revision
                        || !self
                            .resources
                            .features()
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .any(|layer| layer.id() == &sync.layer)
                    {
                        return;
                    }
                    let changed = self
                        .resources
                        .features()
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
                    if !changed {
                        return;
                    }
                    self.dispatch_feature(FeatureCommand::SetLabelReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(review),
                    });
                }
            });
        }
    }

    /// Fetch every label's segment map status (`visible_only`: just the visible labels that
    /// have a map, for the periodic multi-client refresh). The revision is part of the tile URL,
    /// so a changed map redraws its tiles.
    pub(in crate::app) fn refresh_segment_maps(self, visible_only: bool) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let names = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| !visible_only || layer.visible)
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        for name in names {
            let target = match api::segment_map_target(&origin, &dataset, &name) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    continue;
                }
            };
            let identity = identity.clone();
            spawn_local(async move {
                if let Ok(status) = get_route(&target).await {
                    if self.accepts_workspace_request(&identity) {
                        self.commit_segment_map_status(&identity, &name, status);
                    }
                }
            });
        }
    }

    /// Commit a response only into the workspace which issued its request.
    ///
    /// Keeping the authority check at the write boundary makes it impossible for an async caller
    /// to accidentally apply a same-named label response after the active dataset has changed.
    pub(in crate::app) fn commit_segment_map_status(
        self,
        identity: &WorkspaceRequestIdentity,
        name: &str,
        status: SegmentMapStatus,
    ) -> bool {
        if !self.accepts_workspace_request(identity) {
            return false;
        }
        let Some(current) = self
            .resources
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
        self.dispatch_feature(FeatureCommand::SetSegmentMap {
            layer: LayerId::new(name),
            value: Some(status),
        });
        true
    }

    pub(in crate::app) fn identity_generation(
        layer: &LabelUiState,
    ) -> Option<&ngff_label_map::Generation> {
        let target = layer.color_domain.as_ref().or_else(|| {
            layer
                .summary
                .identity_graph
                .as_ref()
                .map(|graph| &graph.default_display_domain)
        })?;
        layer.summary.identity_generations.get(target)
    }

    pub(in crate::app) fn selection_generation(
        layer: &LabelUiState,
        selected: &LabelInspection,
    ) -> Option<ngff_label_map::Generation> {
        selected
            .display_entity
            .as_ref()
            .and_then(|entity| layer.summary.identity_generations.get(&entity.domain))
            .or_else(|| Self::identity_generation(layer))
            .cloned()
    }

    /// Merge segments `a` and `b` of label `name` at the revision this client last saw.
    pub(in crate::app) fn merge_segments(self, name: String, a: u64, b: u64) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let expected_revision = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision))
            .unwrap_or(0);
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapMerge>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: dataset.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            let request = SegmentMergeRequest {
                expected_revision,
                a,
                b,
            };
            match post_route(&target, &request).await {
                Ok(response) => {
                    self.commit_segment_map_status(&identity, &name, response.status);
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("merge {a} + {b}: {message}"));
                    self.refresh_segment_maps(false);
                }
                Err(_) => {}
            }
        });
    }

    /// Undo the latest live edit of label `name`'s segment map.
    pub(in crate::app) fn undo_segment_map(self, name: String) {
        let (Some(identity), Some(expected_revision)) = (
            self.workspace_request_identity(),
            self.resources
                .features()
                .label_layers()
                .get_untracked()
                .iter()
                .find(|layer| layer.summary.name == name)
                .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision)),
        ) else {
            return;
        };
        let dataset = identity.route_name.clone();
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapUndo>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: dataset.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            match post_route(&target, &SegmentUndoRequest { expected_revision }).await {
                Ok(response) => {
                    self.commit_segment_map_status(&identity, &name, response.status);
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("undo merge: {message}"));
                    self.refresh_segment_maps(false);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn mutate_label_review(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(layer) = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let timepoint = self.resources.workspace().timepoint.get_untracked();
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
                        .map(|local_id| ngff_label_map::EntityKey {
                            domain: domain.clone(),
                            id: match scope {
                                ngff_label_map::IdScope::Dataset => {
                                    ngff_label_map::ScopedId::dataset(local_id)
                                }
                                ngff_label_map::IdScope::Timepoint => {
                                    ngff_label_map::ScopedId::at_time(timepoint, local_id)
                                }
                            },
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let target = match api::route_target::<newvolim_api_contracts::endpoints::LabelsReviewEdit>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: dataset.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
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
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.dispatch_feature(FeatureCommand::SetLabelReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(updated),
                    });
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string());
                    self.refresh_label_reviews();
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn mutate_object_review(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(layer) = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let entities = layer
            .summary
            .identity_domain
            .as_ref()
            .map(|domain| {
                ids.iter()
                    .copied()
                    .map(|local_id| ngff_label_map::EntityKey {
                        domain: domain.clone(),
                        id: ngff_label_map::ScopedId::dataset(local_id),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let deleted_id = (operation == ReviewOperation::Delete)
            .then(|| ids.first().copied())
            .flatten();
        let target = match api::route_target::<newvolim_api_contracts::endpoints::ObjectsReviewEdit>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset: dataset.clone(),
                objects: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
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
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.dispatch_feature(FeatureCommand::SetObjectReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(updated),
                    });
                    self.dispatch_feature(FeatureCommand::SetObjectSelection {
                        layer: LayerId::new(name.clone()),
                        value: None,
                    });
                    self.reload_object_layer(name.clone());
                    if let Some(id) = deleted_id {
                        self.resources.measurements().apply(
                            crate::app::MeasurementCommand::ReviewUndoOffered {
                                layer: name.clone(),
                                object_id: id,
                            },
                        );
                    } else if operation == ReviewOperation::Restore {
                        self.resources
                            .measurements()
                            .apply(crate::app::MeasurementCommand::ReviewUndoDismissed);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string());
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn trash_segmentation(self, name: String) {
        let segmentation = self
            .resources
            .features()
            .segmentations()
            .get_untracked()
            .into_iter()
            .find(|segmentation| segmentation.name == name);
        let contents = segmentation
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
            .unwrap_or_else(|| "its label, object, and review groups".into());
        if !window()
            .confirm_with_message(&format!(
                "Move segmentation result ‘{name}’ to this dataset's trash?\n\nThis moves {contents}."
            ))
            .unwrap_or(false)
        {
            return;
        }
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let store = self.resources.measurements();
        let empty = newvolim_protocol::NoParameters {};
        let target = api::route_target::<newvolim_api_contracts::endpoints::SegmentationsTrash>(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetSegmentationPath {
                dataset: identity.route_name.clone(),
                name: name.clone(),
            },
            &empty,
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_workspace_request(&identity) {
                return;
            }
            match result {
                Ok(_) => {
                    if store
                        .gate_editor()
                        .get_untracked()
                        .is_some_and(|editor| editor.object_name == name)
                    {
                        self.close_gate_editor();
                    }
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn refresh_segmentation_trash(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let features = self.resources.features();
        let target =
            match api::route_target::<newvolim_api_contracts::endpoints::SegmentationsTrashList>(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: identity.route_name.clone(),
                },
                &newvolim_protocol::NoParameters {},
            ) {
                Ok(target) => target,
                Err(message) => return self.fail(message.to_string()),
            };
        spawn_local(async move {
            let result = get_route(&target).await;
            if !self.accepts_workspace_request(&identity) {
                return;
            }
            match result {
                Ok(entries) => {
                    features.dispatch_domain(FeatureDomainCommand::LoadSegmentationTrash(entries));
                }
                Err(message) => self.fail(format!("segmentation trash: {message}")),
            }
        });
    }

    pub(in crate::app) fn restore_segmentation(self, id: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let target =
            match api::route_target::<newvolim_api_contracts::endpoints::SegmentationsRestore>(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: identity.route_name.clone(),
                    id: id.clone(),
                },
                &newvolim_protocol::NoParameters {},
            ) {
                Ok(target) => target,
                Err(message) => return self.fail(message.to_string()),
            };
        spawn_local(async move {
            let result = post_route(&target, &()).await;
            if !self.accepts_workspace_request(&identity) {
                return;
            }
            match result {
                Ok(_) => {
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message.to_string()),
            }
        });
    }

    pub(in crate::app) fn open_gate_editor(self, name: String) {
        let Some(layer) = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let numeric = gateable_columns(
            &layer,
            &self.resources.features().tracking().get_untracked(),
        );
        let Some(x) = numeric.first().cloned() else {
            self.fail("gating requires a numeric column");
            return;
        };
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::GateDraftCleared);
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::Open(GateEditorState {
                    object_name: name,
                    plot: crate::app::GatePlotSpec::Histogram { x },
                    lut: MeasurementLut::default(),
                    gate: GateDefinition::default(),
                    response: None,
                    loading: true,
                    error: None,
                }),
            ));
        let current_preset = self.resources.presentation().pane_preset().get_untracked();
        if !matches!(
            current_preset,
            PanePreset::VolumeGate | PanePreset::TwoDGate
        ) {
            self.resources.presentation().apply(
                crate::app::PresentationCommand::PreviousPaneRemembered(Some(current_preset)),
            );
            if self
                .resources
                .workspace()
                .voxel_shape
                .get_untracked()
                .is_some_and(|shape| shape[2] > 1)
            {
                self.resources
                    .presentation()
                    .apply(crate::app::PresentationCommand::ViewSelected(
                        ViewMode::Grid,
                    ));
                self.resources.presentation().apply(
                    crate::app::PresentationCommand::PaneLayoutSelected(PanePreset::VolumeGate),
                );
            } else {
                self.resources
                    .presentation()
                    .apply(crate::app::PresentationCommand::ViewSelected(ViewMode::Xy));
                self.resources.presentation().apply(
                    crate::app::PresentationCommand::PaneLayoutSelected(PanePreset::TwoDGate),
                );
            }
        }
        self.relayout();
        self.request_gate_plot();
    }

    pub(in crate::app) fn close_gate_editor(self) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::Close,
            ));
        for layer in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.display_mode == ObjectDisplayMode::Gated)
        {
            self.dispatch_feature(FeatureCommand::SetObjectDisplayMode {
                layer: layer.id().clone(),
                value: ObjectDisplayMode::All,
            });
        }
        let fallback = if self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] > 1)
        {
            PanePreset::VolumeReview
        } else {
            PanePreset::TwoDReview
        };
        self.set_pane_preset(
            self.resources
                .presentation()
                .previous_preset()
                .unwrap_or(fallback),
        );
        self.resources.presentation().apply(
            crate::app::PresentationCommand::PreviousPaneRemembered(None),
        );
    }

    pub(in crate::app) fn request_gate_plot(self) {
        let store = self.resources.measurements();
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let (Some(dataset), Some(editor)) = (
            self.dataset.get_untracked(),
            store.gate_editor().get_untracked(),
        ) else {
            return;
        };
        let generation = store.gate_generation().wrapping_add(1);
        let controller = match web_sys::AbortController::new() {
            Ok(controller) => controller,
            Err(_) => return,
        };
        store.apply(crate::app::MeasurementCommand::Gate(
            crate::app::GateTransition::RequestStarted {
                generation,
                abort: Some(controller.clone()),
            },
        ));
        let empty = newvolim_protocol::NoParameters {};
        let target = api::route_target::<newvolim_api_contracts::endpoints::ObjectGatePlot>(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset,
                objects: editor.object_name.clone(),
            },
            &empty,
        );
        let (kind, x, y, color) = match editor.plot {
            crate::app::GatePlotSpec::Histogram { x } => (GatePlotKind::Histogram, x, None, None),
            crate::app::GatePlotSpec::Scatter { x, y, color } => {
                (GatePlotKind::Scatter, x, Some(y), color)
            }
        };
        let request = GatePlotRequest {
            kind,
            x,
            y,
            color,
            x_range: None,
            bins: 64,
            gate: editor.gate,
        };
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_abortable(&target, &request, &controller.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts_workspace_request(&identity) || store.gate_generation() != generation {
                return;
            }
            store.apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::RequestFinished {
                    generation,
                    result: result.map_err(|message| message.to_string()),
                },
            ));
        });
    }

    pub(in crate::app) fn schedule_gate_plot(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let store = self.resources.measurements();
        let generation = store.gate_generation().wrapping_add(1);
        store.apply(crate::app::MeasurementCommand::Gate(
            crate::app::GateTransition::RequestScheduled(generation),
        ));
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(100).await;
            if self.accepts_workspace_request(&identity) && store.gate_generation() == generation {
                self.request_gate_plot();
            }
        });
    }

    pub(in crate::app) fn apply_gate_to_review(self, operation: GateReviewOperation) {
        let (Some(identity), Some(editor)) = (
            self.workspace_request_identity(),
            self.resources.measurements().gate_editor().get_untracked(),
        ) else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(review) = self
            .resources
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
            dataset: dataset.clone(),
            objects: name.clone(),
        };
        let empty = newvolim_protocol::NoParameters {};
        let evaluate_target = match api::route_target::<
            newvolim_api_contracts::endpoints::ObjectGateEvaluate,
        >(&self.origin.get_untracked(), &path, &empty)
        {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        let review_target = match api::route_target::<
            newvolim_api_contracts::endpoints::ObjectReviewFromGate,
        >(&self.origin.get_untracked(), &path, &empty)
        {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            let evaluated = match post_route(
                &evaluate_target,
                &GateEvaluateRequest {
                    gate: editor.gate.clone(),
                },
            )
            .await
            {
                Ok(evaluated) if self.accepts_workspace_request(&identity) => evaluated,
                Ok(_) => return,
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string());
                    return;
                }
                Err(_) => return,
            };
            if evaluated.review_revision != review.revision {
                self.fail("Review state changed while evaluating the gate; try again.");
                self.refresh_object_reviews();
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
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.dispatch_feature(FeatureCommand::SetObjectReview {
                        layer: LayerId::new(name.clone()),
                        value: Some(updated),
                    });
                    self.reload_object_layer(name.clone());
                    self.request_gate_plot();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string());
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn export_objects(self, name: String, population: ExportPopulation) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let gate = (matches!(population, ExportPopulation::Gated))
            .then(|| self.resources.measurements().gate_editor().get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        if matches!(population, ExportPopulation::Gated) && gate.is_none() {
            self.fail("Open a gate for this segmentation before exporting gated objects.");
            return;
        }
        let empty = newvolim_protocol::NoParameters {};
        let target = api::route_target::<newvolim_api_contracts::endpoints::ObjectExport>(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetObjectsPath {
                dataset: identity.route_name.clone(),
                objects: name.clone(),
            },
            &empty,
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_bytes(&target, &ExportRequest { population, gate }).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(bytes) if self.accepts_workspace_request(&identity) => {
                    if let Err(message) = download_bytes(&bytes, &format!("{name}-objects.csv")) {
                        self.fail(message.to_string());
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn set_gate_kind(self, kind: GatePlotKind) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::KindSelected(kind),
            ));
        self.request_gate_plot();
    }

    pub(in crate::app) fn set_gate_axis(self, axis: usize, column: String) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::AxisSelected { axis, column },
            ));
        self.request_gate_plot();
    }

    pub(in crate::app) fn set_gate_color(self, column: String) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::ColorSelected((!column.is_empty()).then_some(column)),
            ));
        self.request_gate_plot();
    }

    pub(in crate::app) fn set_gate_lut(self, lut: MeasurementLut) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::LutSelected(lut),
            ));
    }

    pub(in crate::app) fn set_range_gate(self, endpoint: usize, value: f64, additive: bool) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::RangeSet {
                    endpoint,
                    value,
                    additive,
                },
            ));
        self.schedule_gate_plot();
    }

    pub(in crate::app) fn set_polygon_gate(self, vertices: Vec<[f64; 2]>, additive: bool) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::PolygonSet { vertices, additive },
            ));
        self.schedule_gate_plot();
    }

    pub(in crate::app) fn remove_gate_clause(self, index: usize) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::Gate(
                crate::app::GateTransition::ClauseRemoved(index),
            ));
        self.schedule_gate_plot();
    }

    pub(in crate::app) fn centre_object(self, centroid: [f64; 3]) {
        self.set_focus(centroid);
        if self.uses_plane_tile_cache() {
            self.resources
                .runtime()
                .apply(crate::app::DatasetRuntimeCommand::TilesInvalidated);
        }
    }

    pub(in crate::app) fn select_and_centre_object(
        self,
        name: String,
        id: u64,
        centroid: [f64; 3],
    ) {
        self.centre_object(centroid);
        self.inspect_object_id(name, id);
    }

    pub(in crate::app) fn inspect_object_id(self, name: String, id: u64) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let layer_id = LayerId::new(name.clone());
        let content_revision = self
            .resources
            .measurements()
            .object_content_revision()
            .get_untracked();
        let target =
            match api::object_item_target(&identity.origin, &identity.route_name, &name, id) {
                Ok(target) => target,
                Err(message) => return self.fail(message.to_string()),
            };
        spawn_local(async move {
            match get_route(&target).await {
                Ok(item)
                    if self.accepts_workspace_request(&identity)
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
                    self.store_selected_object(&name, item)
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("object inspection: {message}"))
                }
                Err(_) => {}
            }
        });
    }

    /// Keep object selection in one place so every selection route updates the slice highlight
    /// and, when requested, the isolated 3D overlay from the same typed identity.
    pub(in crate::app) fn store_selected_object(self, name: &str, item: serde_json::Value) {
        let Some((isolate, record)) = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| {
                typed_object_record(&layer.summary, item)
                    .map(|record| (layer.isolate_selected_3d, record))
            })
        else {
            self.fail(format!(
                "object inspection for {name} did not contain its declared identity"
            ));
            return;
        };
        let object_ids = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .map(|layer| layer.id().clone())
            .collect::<Vec<_>>();
        for layer in object_ids {
            self.dispatch_feature(FeatureCommand::SetObjectSelection {
                value: (layer.as_str() == name).then(|| record.clone()),
                layer,
            });
        }
        if !isolate {
            self.dispatch_feature(FeatureCommand::SetObjectIsolateSelected3d {
                layer: LayerId::new(name),
                value: false,
            });
        }
        if let Some(id) = self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(selected_object_id)
        {
            self.set_ui_status(format!("Selected {name} · ID {id}"));
            // A segmentation result can expose both a label image and its measurement table.
            // Their declared identity contract means selecting either representation selects the
            // same biological object; keep the mask editor and 3D mask highlight in sync.
            if let Some(label) = self
                .resources
                .features()
                .segmentations()
                .get_untracked()
                .into_iter()
                .find(|result| result.reviewable && result.objects.as_deref() == Some(name))
                .and_then(|result| result.label)
            {
                self.select_proof_segment(label, id);
            }
        }
    }

    pub(in crate::app) fn load_plane_objects(self, plane: Plane, bounds: [f64; 6]) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::PlaneBoundsObserved { plane, bounds });
        let tracking_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Tracking,
            ));
        let measurements_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Measurements,
            ));
        if tracking_enabled {
            self.load_trails(plane, bounds);
        }
        if !measurements_enabled {
            return;
        }
        for name in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
            .map(|layer| layer.summary.name)
        {
            self.load_object_layer(name, bounds, 140, plane);
        }
        // 3D markers cover the whole dataset, independent of the triggering 2D viewport.
        let key = Some((
            self.object_overlay_requests(),
            self.resources
                .measurements()
                .object_presentation_revision()
                .get_untracked(),
        ));
        if self.resources.measurements().last_overlay_key() != key {
            self.resources
                .measurements()
                .apply(crate::app::MeasurementCommand::OverlayRequestChanged(key));
            self.request_volume();
        }
    }

    pub(in crate::app) fn reload_object_layer(self, name: String) {
        self.resources
            .measurements()
            .apply(crate::app::MeasurementCommand::ObjectContentChanged);
        for (plane, bounds) in self
            .resources
            .measurements()
            .last_plane_object_bounds()
            .iter()
        {
            if let Some(bounds) = *bounds {
                self.load_object_layer(name.clone(), bounds, 0, plane);
            }
        }
    }

    pub(in crate::app) fn load_object_layer(
        self,
        name: String,
        bounds: [f64; 6],
        delay_ms: u32,
        plane: Plane,
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let store = self.resources.measurements();
        let features = self.resources.features();
        let Some(layer) = store
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.visible && layer.summary.name == name)
        else {
            return;
        };
        let generation_key = format!("{name}#{}", plane.route_token());
        let generation = store
            .object_query_generations()
            .get(&generation_key)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        store.apply(crate::app::MeasurementCommand::ObjectQueryStarted {
            key: generation_key.clone(),
            generation,
        });
        let gate = (layer.display_mode == ObjectDisplayMode::Gated)
            .then(|| store.gate_editor().get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        let target = match api::objects_target(
            &identity.origin,
            &identity.route_name,
            &name,
            bounds,
            layer.display_mode == ObjectDisplayMode::Toggled,
            gate.as_ref(),
            layer
                .summary
                .timepoints
                .map(|_| self.resources.workspace().timepoint.get_untracked()),
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        let columns = layer.summary.columns.clone();
        spawn_local(async move {
            if delay_ms > 0 {
                gloo_timers::future::TimeoutFuture::new(delay_ms).await;
            }
            let current = || {
                self.accepts_workspace_request(&identity)
                    && store
                        .object_query_generations()
                        .get(&generation_key)
                        .copied()
                        == Some(generation)
            };
            if !current() {
                return;
            }
            match get_route(&target).await {
                Ok(mut result) if current() => {
                    if let Some((index, ids)) = self.tracking_point_filter(&name, &columns) {
                        result.points.retain(|p| {
                            p.values
                                .get(index)
                                .copied()
                                .flatten()
                                .is_some_and(|v| ids.contains(&(v as u64)))
                        });
                    }
                    if features.trail_settings().get_untracked().selected_only {
                        result.total = result.points.len();
                    }
                    self.dispatch_feature(FeatureCommand::SetObjectPlaneData {
                        layer: LayerId::new(name.clone()),
                        plane,
                        points: result.points,
                        total: result.total,
                        too_dense: result.too_dense,
                        decimated: result.decimated,
                    });
                }
                Ok(_) => {}
                Err(message) if current() => self.fail(format!("objects {name}: {message}")),
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn inspect_features(
        self,
        xyz: [u32; 3],
        plane: Plane,
        at: [f64; 2],
        world_per_screen: f64,
        additive: bool,
    ) {
        let [x, y, z] = xyz;
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let features = self.resources.features();
        if !additive {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::ClearAllLabelSelections);
        }
        for layer in self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible && label_supports_plane(v.summary.shape_xyz, plane))
        {
            let name = layer.summary.name.clone();
            let target = match api::label_value_target(
                &origin,
                &dataset,
                &name,
                x,
                y,
                z,
                self.resources.workspace().timepoint.get_untracked(),
            ) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    continue;
                }
            };
            let request_identity = identity.clone();
            spawn_local(async move {
                let result = get_route(&target).await;
                if !self.accepts_workspace_request(&request_identity) {
                    return;
                }
                match result {
                    Ok(value) => {
                        if self.proof_click(&name, &value, xyz, additive) {
                            return;
                        }
                        self.select_track_from_label(&name, value.id);
                        let selected_id = value.id;
                        let is_active_proof_layer = self
                            .proof_layer()
                            .is_some_and(|layer| layer.summary.name == name);
                        let current = features
                            .label_layers()
                            .get_untracked()
                            .into_iter()
                            .find(|layer| layer.summary.name == name);
                        let merge = current.as_ref().and_then(|layer| match layer.merge_pick {
                            Some(MergePick::Second(first))
                                if value.id != 0 && first != value.id =>
                            {
                                Some((first, value.id))
                            }
                            _ => None,
                        });
                        if value.id != 0 {
                            if let Some(layer) = current.as_ref() {
                                let next = match layer.merge_pick {
                                    Some(MergePick::First) => Some(MergePick::Second(value.id)),
                                    Some(MergePick::Second(first)) if first != value.id => None,
                                    other => other,
                                };
                                self.dispatch_feature(FeatureCommand::SetMergePick {
                                    layer: layer.id().clone(),
                                    value: next,
                                });
                            }
                        }
                        self.dispatch_feature(FeatureCommand::SelectLabel {
                            layer: LayerId::new(name.clone()),
                            value,
                            additive,
                        });
                        let selected_after = self
                            .resources
                            .features()
                            .label_layers()
                            .get_untracked()
                            .into_iter()
                            .find(|layer| layer.summary.name == name)
                            .and_then(|layer| layer.selected.map(|value| value.id));
                        if let Some((a, b)) = merge {
                            self.merge_segments(name.clone(), a, b);
                        }
                        if is_active_proof_layer && merge.is_none() && additive {
                            self.sync_proof_selection_target(&name, selected_after);
                        } else if is_active_proof_layer && merge.is_none() {
                            // Ordinary label inspection and the Edit mask Select tool must feed
                            // the same selection state. This also fetches the fragment count and
                            // refreshes an enabled 3D highlight.
                            self.select_proof_segment(name.clone(), selected_id);
                        }
                    }
                    Err(message) => self.fail(format!("label inspection: {message}")),
                }
            });
        }
        let mut nearest = None::<(f64, String, usize)>;
        for layer in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible)
        {
            let points = layer.plane_points.get(plane);
            let (h_axis, v_axis, _) = plane.axes();
            for point in points {
                let coordinates = [point.x, point.y, point.z];
                let distance = (coordinates[h_axis] - at[0]).hypot(coordinates[v_axis] - at[1]);
                if distance <= layer.size * world_per_screen
                    && nearest.as_ref().is_none_or(|v| distance < v.0)
                {
                    nearest = Some((distance, layer.summary.name.clone(), point.row));
                }
            }
        }
        if let Some((_, name, row)) = nearest {
            let target = match api::object_row_target(&origin, &dataset, &name, row) {
                Ok(target) => target,
                Err(message) => return self.fail(message.to_string()),
            };
            let Some(identity) = self.workspace_request_identity() else {
                return;
            };
            let layer_id = LayerId::new(name.clone());
            let content_revision = self
                .resources
                .measurements()
                .object_content_revision()
                .get_untracked();
            spawn_local(async move {
                match get_route(&target).await {
                    Ok(value)
                        if self.accepts_workspace_request(&identity)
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
                        self.select_track_from_object(&name, &value);
                        self.store_selected_object(&name, value);
                    }
                    Ok(_) => {}
                    Err(message) if self.accepts_workspace_request(&identity) => {
                        self.fail(format!("object inspection: {message}"))
                    }
                    Err(_) => {}
                }
            })
        }
    }

    pub(in crate::app) fn inspect_hovered_labels(self, plane: Plane, xyz: [u32; 3]) {
        let [x, y, z] = xyz;
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let features = self.resources.features();
        let names = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        let generation = self
            .resources
            .features()
            .label_hover_generation()
            .wrapping_add(1);
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::BeginLabelHover { generation });
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(60).await;
            if !self.accepts_workspace_request(&identity)
                || features.label_hover_generation() != generation
            {
                return;
            }
            features.dispatch_domain(FeatureDomainCommand::SetLabelHoverPosition {
                generation,
                plane,
                xyz,
            });
            for name in names {
                let target = match api::label_value_target(
                    &origin,
                    &dataset,
                    &name,
                    x,
                    y,
                    z,
                    self.resources.workspace().timepoint.get_untracked(),
                ) {
                    Ok(target) => target,
                    Err(message) => {
                        self.fail(message.to_string());
                        continue;
                    }
                };
                let request_identity = identity.clone();
                spawn_local(async move {
                    let Ok(value) = get_route(&target).await else {
                        if self.accepts_workspace_request(&request_identity)
                            && features.label_hover_generation() == generation
                        {
                            features.dispatch_domain(FeatureDomainCommand::RemoveHoveredLabel(
                                name.clone(),
                            ));
                        }
                        return;
                    };
                    if !self.accepts_workspace_request(&request_identity)
                        || features.label_hover_generation() != generation
                    {
                        return;
                    }
                    if value.id != 0 {
                        features.dispatch_domain(FeatureDomainCommand::PutHoveredLabel {
                            layer: name,
                            value,
                        });
                    } else {
                        features.dispatch_domain(FeatureDomainCommand::RemoveHoveredLabel(name));
                    }
                });
            }
        });
    }

    pub(in crate::app) fn open_label_context(self, x: u32, y: u32, z: u32, client: [i32; 2]) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let store = self.resources.measurements();
        let segmentations = self.resources.features().segmentations().get_untracked();
        for label in self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let has_map = label.summary.has_segment_map
                || label.segment_map.as_ref().is_some_and(|m| m.present);
            let objects = match segmentations
                .iter()
                .find(|result| result.label.as_deref() == Some(&label.summary.name))
            {
                Some(result) => result.objects.clone(),
                None if has_map => None,
                None => continue,
            };
            let label_name = label.summary.name.clone();
            let value_target = match api::label_value_target(
                &origin,
                &dataset,
                &label.summary.name,
                x,
                y,
                z,
                self.resources.workspace().timepoint.get_untracked(),
            ) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    continue;
                }
            };
            let item_origin = origin.clone();
            let item_dataset = dataset.clone();
            let request_identity = identity.clone();
            spawn_local(async move {
                let Ok(label) = get_route(&value_target).await else {
                    return;
                };
                if !self.accepts_workspace_request(&request_identity) || label.id == 0 {
                    return;
                }
                let proof = has_map.then(|| ProofContext {
                    layer: label_name.clone(),
                    segment: label.id,
                    xyz: [x, y, z],
                });
                let Some(objects) = objects else {
                    let status_target =
                        api::route_target::<newvolim_api_contracts::endpoints::LabelsReviewItem>(
                            &item_origin,
                            &newvolim_api_contracts::endpoints::DatasetLabelItemPath {
                                dataset: item_dataset.clone(),
                                label: label_name.clone(),
                                id: label.id,
                            },
                            &newvolim_protocol::NoParameters {},
                        );
                    let toggled = match status_target {
                        Ok(target) => get_route(&target).await.ok(),
                        Err(_) => None,
                    }
                    .and_then(|value| value.get("toggled").and_then(|value| value.as_bool()))
                    .unwrap_or(true);
                    if !self.accepts_workspace_request(&request_identity) {
                        return;
                    }
                    store.apply(crate::app::MeasurementCommand::ObjectContextOpened(
                        ObjectContextMenu {
                            client,
                            object_name: label_name,
                            id: label.id,
                            toggled,
                            centroid: [x as f64, y as f64, z as f64],
                            label_only: true,
                            proof: proof.clone(),
                        },
                    ));
                    return;
                };
                let target = match api::object_item_target(
                    &item_origin,
                    &item_dataset,
                    &objects,
                    label.id,
                ) {
                    Ok(target) => target,
                    Err(message) => {
                        self.fail(message.to_string());
                        return;
                    }
                };
                match get_route(&target).await {
                    Ok(item) if self.accepts_workspace_request(&request_identity) => {
                        let centroid = [
                            item.get("x")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(x as f64),
                            item.get("y")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(y as f64),
                            item.get("z")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(z as f64),
                        ];
                        let toggled = item
                            .get("toggled")
                            .and_then(|value| value.as_bool())
                            .unwrap_or(true);
                        store.apply(crate::app::MeasurementCommand::ObjectContextOpened(
                            ObjectContextMenu {
                                client,
                                object_name: objects.clone(),
                                id: label.id,
                                toggled,
                                centroid,
                                label_only: false,
                                proof: proof.clone(),
                            },
                        ));
                        self.store_selected_object(&objects, item);
                    }
                    Ok(_) => {}
                    Err(message) if self.accepts_workspace_request(&request_identity) => {
                        self.fail(format!("label object inspection: {message}"))
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn clear_hovered_labels(self) {
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::ClearLabelHover);
    }

    pub(in crate::app) fn count_regions(self, label: String, objects: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let features = self.resources.features();
        let target = api::route_target::<newvolim_api_contracts::endpoints::DatasetRegions>(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetPath { dataset },
            &newvolim_api_contracts::endpoints::RegionQuery { label, objects },
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(rows) if self.accepts_workspace_request(&identity) => {
                    features.dispatch_domain(FeatureDomainCommand::LoadRegionCounts(rows));
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("region counts: {message}"))
                }
                Err(_) => {}
            }
        })
    }
}
