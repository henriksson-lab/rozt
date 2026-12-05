//! Latest-only label inspection, hover, context-menu, and region-count requests.
//! Part of the segmentation feature boundary.

use super::requests::WorkspaceRequestController;
use super::resources::LabelContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::core::plane_support::label_supports_plane;
use crate::app::features::labels::proofread::ProofContext;
use crate::app::features::measurements::object_ui_state::ObjectContextMenu;
use crate::app::services::feature_store::LabelCommand;
use crate::app::services::http_client::get_route;
use crate::app::services::measurement_store::MeasurementCommand;
use leptos::prelude::{Callable, Callback, GetUntracked};
use leptos::task::spawn_local;
use newvolim_protocol::{LabelInspection, OrthogonalPlane as Plane};

#[derive(Clone, Copy)]
pub(in crate::app) struct LabelInspectionController {
    contexts: LabelContextAuthority,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
}

impl LabelInspectionController {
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

    pub(in crate::app) fn inspect(
        self,
        xyz: [u32; 3],
        plane: Plane,
        additive: bool,
        selected: Callback<(String, LabelInspection)>,
    ) {
        let context_stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        if !additive {
            context_stores
                .features()
                .dispatch_label(&LabelCommand::ClearAllSelections);
        }
        let [x, y, z] = xyz;
        for layer in context_stores
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
        {
            let name = layer.summary.name;
            let target = match crate::transport::annotations::label_value_target(
                &identity.origin,
                &identity.route_name,
                &name,
                x,
                y,
                z,
                context_stores.workspace().timepoint.get_untracked(),
            ) {
                Ok(target) => target,
                Err(error) => {
                    self.shell.fail(error.to_string());
                    continue;
                }
            };
            let request_identity = identity.clone();
            spawn_local(async move {
                match get_route(&target).await {
                    Ok(value) if self.requests.accepts(&request_identity) => {
                        selected.run((name, value));
                    }
                    Ok(_) => {}
                    Err(error) if self.requests.accepts(&request_identity) => {
                        self.shell.fail(format!("label inspection: {error}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn hover(self, plane: Plane, xyz: [u32; 3]) {
        let context_stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let [x, y, z] = xyz;
        let features = context_stores.features();
        let names = features
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        let generation = features.label_hover_generation().wrapping_add(1);
        features.dispatch_label(&LabelCommand::BeginHover { generation });
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(60).await;
            if !self.requests.accepts(&identity) || features.label_hover_generation() != generation
            {
                return;
            }
            features.dispatch_label(&LabelCommand::SetHoverPosition {
                generation,
                plane,
                xyz,
            });
            for name in names {
                let target = match crate::transport::annotations::label_value_target(
                    &identity.origin,
                    &identity.route_name,
                    &name,
                    x,
                    y,
                    z,
                    context_stores.workspace().timepoint.get_untracked(),
                ) {
                    Ok(target) => target,
                    Err(error) => {
                        self.shell.fail(error.to_string());
                        continue;
                    }
                };
                let request_identity = identity.clone();
                spawn_local(async move {
                    let Ok(value) = get_route(&target).await else {
                        if self.requests.accepts(&request_identity)
                            && features.label_hover_generation() == generation
                        {
                            features.dispatch_label(&LabelCommand::RemoveHovered(name));
                        }
                        return;
                    };
                    if !self.requests.accepts(&request_identity)
                        || features.label_hover_generation() != generation
                    {
                        return;
                    }
                    if value.id == 0 {
                        features.dispatch_label(&LabelCommand::RemoveHovered(name));
                    } else {
                        features.dispatch_label(&LabelCommand::PutHovered { layer: name, value });
                    }
                });
            }
        });
    }

    pub(in crate::app) fn clear_hover(self) {
        self.contexts
            .capture()
            .features()
            .dispatch_label(&LabelCommand::ClearHover);
    }

    pub(in crate::app) fn open_context(
        self,
        xyz: [u32; 3],
        client: [i32; 2],
        admit: Callback<(), bool>,
        object_selected: Callback<(String, serde_json::Value)>,
    ) {
        let context_stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let [x, y, z] = xyz;
        let store = context_stores.measurements();
        let segmentations = context_stores.features().segmentations().get_untracked();
        for label in context_stores
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let has_map = label.summary.has_segment_map
                || label.segment_map.as_ref().is_some_and(|map| map.present);
            let objects = match segmentations
                .iter()
                .find(|result| result.label.as_deref() == Some(&label.summary.name))
            {
                Some(result) => result.objects.clone(),
                None if has_map => None,
                None => continue,
            };
            let label_name = label.summary.name;
            let value_target = match crate::transport::annotations::label_value_target(
                &identity.origin,
                &identity.route_name,
                &label_name,
                x,
                y,
                z,
                context_stores.workspace().timepoint.get_untracked(),
            ) {
                Ok(target) => target,
                Err(error) => {
                    self.shell.fail(error.to_string());
                    continue;
                }
            };
            let request_identity = identity.clone();
            spawn_local(async move {
                let Ok(label) = get_route(&value_target).await else {
                    return;
                };
                if !self.requests.accepts(&request_identity) || !admit.run(()) || label.id == 0 {
                    return;
                }
                let proof = has_map.then(|| ProofContext {
                    layer: label_name.clone(),
                    segment: label.id,
                    xyz,
                });
                let Some(objects) = objects else {
                    let target = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::LabelsReviewItem,
                    >(
                        request_identity.origin.as_str(),
                        &newvolim_api_contracts::endpoints::DatasetLabelItemPath {
                            dataset: request_identity.route_name.clone(),
                            label: label_name.clone(),
                            id: label.id,
                        },
                        &newvolim_protocol::NoParameters {},
                    );
                    let toggled = match target {
                        Ok(target) => get_route(&target).await.ok(),
                        Err(_) => None,
                    }
                    .and_then(|value| value.get("toggled").and_then(|value| value.as_bool()))
                    .unwrap_or(true);
                    if self.requests.accepts(&request_identity) && admit.run(()) {
                        store.apply(MeasurementCommand::ObjectContextOpened(ObjectContextMenu {
                            client,
                            object_name: label_name,
                            id: label.id,
                            row: None,
                            has_id: true,
                            overlapping: Vec::new(),
                            toggled,
                            centroid: [x as f64, y as f64, z as f64],
                            label_only: true,
                            proof,
                        }));
                    }
                    return;
                };
                let target = match crate::transport::annotations::object_item_target(
                    &request_identity.origin,
                    &request_identity.route_name,
                    &objects,
                    label.id,
                ) {
                    Ok(target) => target,
                    Err(error) => return self.shell.fail(error.to_string()),
                };
                match get_route(&target).await {
                    Ok(item) if self.requests.accepts(&request_identity) && admit.run(()) => {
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
                        store.apply(MeasurementCommand::ObjectContextOpened(ObjectContextMenu {
                            client,
                            object_name: objects.clone(),
                            id: label.id,
                            row: None,
                            has_id: true,
                            overlapping: Vec::new(),
                            toggled,
                            centroid,
                            label_only: false,
                            proof,
                        }));
                        object_selected.run((objects, item));
                    }
                    Ok(_) => {}
                    Err(error) if self.requests.accepts(&request_identity) && admit.run(()) => {
                        self.shell.fail(format!("label object inspection: {error}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(in crate::app) fn count_regions(self, label: String, objects: String) {
        let context_stores = self.contexts.capture();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let features = context_stores.features();
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetRegions,
        >(
            identity.origin.as_str(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: identity.route_name.clone(),
            },
            &newvolim_api_contracts::endpoints::RegionQuery { label, objects },
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(rows) if self.requests.accepts(&identity) => {
                    features.dispatch_label(&LabelCommand::LoadRegionCounts(rows));
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(format!("region counts: {error}"));
                }
                Err(_) => {}
            }
        });
    }
}
