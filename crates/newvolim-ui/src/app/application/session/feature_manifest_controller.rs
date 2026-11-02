//! Dataset feature-manifest discovery, reconciliation, and request admission.

use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::app::features::labels::ui_state::LabelUiState;
use crate::app::features::measurements::object_ui_state::ObjectUiState;
use crate::app::features::measurements::ui_state::MeasurementUiState;
use crate::app::services::feature_store::{FeatureDomainCommand, LayerId};
use crate::app::services::http_client::get_route;
use crate::label_presentation::Label3dMode;
use crate::measurement_gate::{default_size_column, ObjectDisplayMode};
use crate::overlay_colors::assign_distinct_colors;
use crate::transport::tracking::PaneTrails;
use leptos::prelude::{request_animation_frame, Callable, Callback, GetUntracked};
use leptos::task::spawn_local;
use newvolim_protocol::PerPlane;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum FeatureManifestEffect {
    ResetTrackingIsolation,
    RefreshObjectReviews,
    RefreshLabelReviews,
    RefreshSegmentMaps,
    RefreshSegmentationTrash,
    UpdateBusy,
    ApplyPendingSharedView,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct FeatureManifestController {
    resources: SessionResources,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl FeatureManifestController {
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

    pub(in crate::app) fn refresh(self, effects: Callback<FeatureManifestEffect>) {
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
        let Some(request_identity) = self.requests.identity() else {
            return;
        };
        let Some(resource_token) = self.resources.begin_request("features") else {
            return;
        };
        let target = match crate::transport::annotations::features_target(
            &request_identity.origin,
            &request_identity.route_name,
        ) {
            Ok(target) => target,
            Err(message) => return self.shell.fail(message.to_string()),
        };
        self.resources
            .measurements()
            .apply(crate::app::services::measurement_store::MeasurementCommand::FeatureLoadStarted);
        effects.run(FeatureManifestEffect::UpdateBusy);
        spawn_local(async move {
            match get_route(&target).await {
                Ok(mut manifest) => {
                    if !self.requests.accepts_metadata(&request_identity)
                        || !self.requests.accepts_resource(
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
                    effects.run(FeatureManifestEffect::ResetTrackingIsolation);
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
                        crate::app::services::measurement_store::MeasurementCommand::ObjectsDiscovered {
                            layers: object_layers,
                            tables: measurement_tables,
                            changed: objects_changed,
                        },
                    );
                    self.resources.measurements().apply(
                        crate::app::services::measurement_store::MeasurementCommand::FeatureGenerationChanged,
                    );
                    if measurements_enabled {
                        effects.run(FeatureManifestEffect::RefreshObjectReviews);
                    }
                    if labels_enabled {
                        effects.run(FeatureManifestEffect::RefreshLabelReviews);
                        effects.run(FeatureManifestEffect::RefreshSegmentMaps);
                        effects.run(FeatureManifestEffect::RefreshSegmentationTrash);
                    }
                    request_animation_frame(move || {
                        if self.requests.accepts_metadata(&request_identity)
                            && self.requests.accepts_resource(
                                &request_identity,
                                "features",
                                resource_token,
                            )
                        {
                            self.resources.measurements().apply(
                                crate::app::services::measurement_store::MeasurementCommand::FeatureLoadFinished,
                            );
                            effects.run(FeatureManifestEffect::UpdateBusy);
                            effects.run(FeatureManifestEffect::ApplyPendingSharedView);
                        }
                    });
                }
                Err(message) => {
                    if self.requests.accepts_metadata(&request_identity)
                        && self.requests.accepts_resource(
                            &request_identity,
                            "features",
                            resource_token,
                        )
                    {
                        self.resources.measurements().apply(
                            crate::app::services::measurement_store::MeasurementCommand::FeatureLoadFinished,
                        );
                        effects.run(FeatureManifestEffect::UpdateBusy);
                        self.shell.fail(format!("feature layers: {message}"));
                    }
                }
            }
        });
    }
}
