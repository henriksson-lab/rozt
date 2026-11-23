//! Ordered annotation persistence owned independently of the session composition root.
//! Part of the annotation feature boundary.

use super::annotation_controller::AnnotationController;
use super::requests::WorkspaceRequestController;
use super::resources::AnnotationContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::services::annotation_store::{
    AnnotationCommand, AnnotationDomainStore, AnnotationViewStyle,
};
use crate::app::services::http_client::{
    delete_route, get_route, post_route, put_route, put_route_binary,
};
use crate::overlay_colors::assign_distinct_colors;
use crate::transport::annotations::AnnotationLayer;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::{request_animation_frame, Callable, Callback, GetUntracked, UnsyncCallback};
use leptos::task::spawn_local;
use newvolim_protocol::{
    AnnotationLayerCreateRequest, AnnotationLayerKind, Axis3, LandmarkCoordinateSpace,
    LandmarkCoordinateSystem,
};
use newvolim_scene::authoring::{Annotation, Geometry};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::app) struct AnnotationMutationController {
    contexts: AnnotationContextAuthority,
    requests: WorkspaceRequestController,
    annotations: AnnotationController,
    shell: SessionShellController,
}

impl AnnotationMutationController {
    pub(in crate::app) fn new(
        contexts: AnnotationContextAuthority,
        requests: WorkspaceRequestController,
        annotations: AnnotationController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            annotations,
            shell,
        }
    }

    fn dataset_id(self) -> Option<String> {
        let context = self.contexts.capture();
        let instance = context.annotations().instance.get_untracked();
        context
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.instance_id == instance)
            .map(|layer| layer.dataset_id)
            // Metadata may resolve the primary route alias while this request is in flight.
            // Use the pinned owner's ID from the start, so that resolution does not change
            // the selected source and silently discard a valid annotation completion.
            .or_else(|| {
                self.requests
                    .identity()
                    .map(|identity| identity.tab_id.authority.dataset_id.as_str().to_owned())
            })
    }

    fn set_layer(
        self,
        annotations: AnnotationDomainStore,
        dataset: &str,
        mut updated: AnnotationLayer,
    ) {
        annotations.upsert_peer_layer(dataset.to_owned(), updated.clone());
        if self.dataset_id().as_deref() != Some(dataset) {
            return;
        }
        let key = format!(
            "annotation:{}:{}",
            annotations.instance.get_untracked(),
            updated.id
        );
        updated.visible = annotations
            .visibility
            .get_untracked()
            .get(&key)
            .copied()
            .unwrap_or(updated.visible);
        annotations.upsert_layer(updated);
    }

    fn reserved_overlay_colors(self) -> Vec<[u8; 3]> {
        let context = self.contexts.capture();
        let mut colors = context
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .flat_map(|layer| layer.channels)
            .map(|channel| channel.color_srgb)
            .collect::<Vec<_>>();
        colors.extend(
            context
                .measurements()
                .object_layers()
                .get_untracked()
                .into_iter()
                .map(|layer| layer.color),
        );
        colors.extend(
            context
                .annotations()
                .styles()
                .values()
                .map(|style| style.class_color),
        );
        colors
    }

    pub(in crate::app) fn pick_landmark_surface(
        self,
        request: newvolim_protocol::LandmarkSurfacePickRequest,
        done: UnsyncCallback<Result<newvolim_protocol::LandmarkSurfacePickResponse, String>>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LandmarksSurfacePick,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: context.dataset().to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route(&target, &request)
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if context.accepts() {
                done.run(result);
            }
        });
    }

    pub(in crate::app) fn refresh_snapshots(self, dataset: String) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let segmentation = self.contexts.capture().segmentation();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationSnapshotsList,
                >(
                    context.origin(),
                    &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await.map_err(|error| error.to_string())
            }
            .await;
            if !context.accepts() {
                return;
            }
            match result {
                Ok(snapshots) => segmentation.apply(
                    crate::app::services::segmentation_store::SegmentationCommand::SnapshotsLoaded(
                        snapshots,
                    ),
                ),
                Err(message) => self.shell.fail(message),
            }
        });
    }

    pub(in crate::app) fn refresh(self, render: Callback<()>, update_busy: Callback<()>) {
        let annotations_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Annotations,
            ));
        let landmarks_enabled =
            crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
                crate::ui_capabilities::OverlayCapability::Landmarks,
            ));
        if !annotations_enabled && !landmarks_enabled {
            return;
        }
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        if annotations_enabled {
            self.refresh_peers();
        }
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(resource_token) = context_stores.begin_request("annotations") else {
            return;
        };
        let voxel_shape = context_stores.workspace().voxel_shape;
        annotations.change_loading_state(true);
        annotations.change_loading_progress(None);
        update_busy.run(());
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsLayers,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(mut layers)
                    if self
                        .requests
                        .accepts_resource(&identity, "annotations", resource_token)
                        && self.dataset_id().as_ref() == Some(&dataset) =>
                {
                    layers.retain(|layer| match layer.kind {
                        AnnotationLayerKind::Annotation => annotations_enabled,
                        AnnotationLayerKind::Landmark => landmarks_enabled,
                    });
                    let mut dirty = annotations
                        .layers
                        .get_untracked()
                        .into_iter()
                        .filter(|layer| {
                            layer.dirty
                                && match layer.kind {
                                    AnnotationLayerKind::Annotation => annotations_enabled,
                                    AnnotationLayerKind::Landmark => landmarks_enabled,
                                }
                        })
                        .map(|layer| (layer.id, layer))
                        .collect::<HashMap<_, _>>();
                    for layer in &mut layers {
                        if let Some(local) = dirty.remove(&layer.id) {
                            if !layer.dirty {
                                *layer = local;
                            }
                        }
                    }
                    layers.extend(dirty.into_values());
                    let instance = annotations.instance.get_untracked();
                    for layer in &mut layers {
                        let key = format!("annotation:{instance}:{}", layer.id);
                        layer.visible = annotations
                            .visibility
                            .get_untracked()
                            .get(&key)
                            .copied()
                            .unwrap_or(layer.visible);
                    }
                    let annotation_count = layers.iter().map(|layer| layer.annotations.len()).sum();
                    let has_annotations = layers
                        .iter()
                        .any(|layer| layer.visible && !layer.annotations.is_empty());
                    let active = annotations.layer.get_untracked();
                    if let Some(id) = active {
                        annotations.change_style(id, self.annotations.current_style());
                    }
                    let color_keys = layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let defaults = assign_distinct_colors(
                        color_keys.iter().map(String::as_str),
                        self.reserved_overlay_colors(),
                    );
                    for (layer, key) in layers.iter().zip(&color_keys) {
                        annotations.ensure_style(
                            layer.id,
                            AnnotationViewStyle {
                                class_color: defaults[key],
                                ..AnnotationViewStyle::default()
                            },
                        );
                    }
                    self.annotations.select_store(
                        annotations,
                        active
                            .filter(|id| {
                                layers.iter().any(|layer| {
                                    layer.id == *id
                                        && (layer.kind == AnnotationLayerKind::Landmark)
                                            == (annotations.editor_active.get_untracked() == 0)
                                })
                            })
                            .or_else(|| {
                                layers
                                    .iter()
                                    .find(|layer| {
                                        (layer.kind == AnnotationLayerKind::Landmark)
                                            == (annotations.editor_active.get_untracked() == 0)
                                    })
                                    .map(|layer| layer.id)
                            }),
                    );
                    annotations.load_layers(layers);
                    annotations.change_loading_progress(Some(annotation_count));
                    if has_annotations
                        && voxel_shape
                            .get_untracked()
                            .is_some_and(|shape| shape[2] > 1)
                    {
                        render.run(());
                    }
                    request_animation_frame(move || {
                        request_animation_frame(move || {
                            if self.requests.accepts_resource(
                                &identity,
                                "annotations",
                                resource_token,
                            ) && self.dataset_id().as_ref() == Some(&dataset)
                            {
                                annotations.change_loading_state(false);
                                annotations.change_loading_progress(None);
                                update_busy.run(());
                            }
                        })
                    });
                }
                Ok(_) => {}
                Err(error)
                    if self
                        .requests
                        .accepts_resource(&identity, "annotations", resource_token)
                        && self.dataset_id().as_ref() == Some(&dataset) =>
                {
                    annotations.change_loading_state(false);
                    annotations.change_loading_progress(None);
                    update_busy.run(());
                    self.shell.fail(error.to_string());
                }
                Err(_) => {}
            }
        });

        let annotations = context_stores.annotations();
        if let Some(context) = self.requests.context() {
            spawn_local(async move {
                let empty = newvolim_protocol::NoParameters {};
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationsRoiTables,
                >(
                    context.origin(),
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: context.dataset().to_owned(),
                    },
                    &empty,
                );
                if let Ok(tables) = match target {
                    Ok(target) => get_route(&target).await,
                    Err(error) => Err(error.into()),
                } {
                    if context.accepts() {
                        annotations.load_roi_tables(tables);
                    }
                }
            });
        }
    }

    pub(in crate::app) fn refresh_peers(self) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let Some(resource_token) = context_stores.begin_request("peer-annotations") else {
            return;
        };
        let annotations = context_stores.annotations();
        let shell = self.shell;
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsInstanceSources,
            >(
                context.origin(),
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: context.dataset().to_owned(),
                },
                &empty,
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(sources) if context.accepts_resource("peer-annotations", resource_token) => {
                    annotations.refresh_peer_sources(sources.sources)
                }
                Ok(_) => {}
                Err(error) if context.accepts_resource("peer-annotations", resource_token) => {
                    shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn create_layer(self, name: String, kind: AnnotationLayerKind) {
        let stores = self.contexts.capture();
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        let coordinate_system = (kind == AnnotationLayerKind::Landmark).then(|| {
            let dimensions = if stores
                .workspace()
                .voxel_shape
                .get_untracked()
                .is_some_and(|shape| shape[2] > 1)
            {
                3
            } else {
                2
            };
            let axes = if dimensions == 3 {
                vec![Axis3::X, Axis3::Y, Axis3::Z]
            } else {
                vec![Axis3::X, Axis3::Y]
            };
            let instance = stores.annotations().instance.get_untracked();
            let source_revision = stores
                .workspace()
                .layers
                .get_untracked()
                .into_iter()
                .find(|layer| layer.instance_id == instance)
                .map(|layer| layer.source_revision)
                .unwrap_or_default();
            LandmarkCoordinateSystem {
                id: format!("dataset:{dataset}:level-zero-voxel-centres"),
                dataset_id: dataset.clone(),
                source_revision,
                axes,
                units: vec![None; dimensions],
                space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
            }
        });
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let annotations = self.contexts.capture().annotations();
        spawn_local(async move {
            let body = AnnotationLayerCreateRequest {
                name,
                kind,
                coordinate_system,
            };
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsLayerCreate,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &body).await,
                Err(error) => Err(error.into()),
            } {
                Ok(layer)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    annotations.change_style(
                        layer.id,
                        AnnotationViewStyle {
                            class_color: color,
                            point_size: if kind == AnnotationLayerKind::Landmark {
                                13.0
                            } else {
                                AnnotationViewStyle::default().point_size
                            },
                            slab: if kind == AnnotationLayerKind::Landmark {
                                8.0
                            } else {
                                AnnotationViewStyle::default().slab
                            },
                            ..AnnotationViewStyle::default()
                        },
                    );
                    self.annotations.select_store(annotations, Some(layer.id));
                    self.set_layer(annotations, &dataset, layer);
                    if kind == AnnotationLayerKind::Landmark {
                        annotations
                            .dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkPlace));
                    }
                    self.shell.clear_error();
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn selected_layer_requires_removal_confirmation(self) -> bool {
        let selected = self.contexts.capture().annotations().layer.get_untracked();
        self.contexts
            .capture()
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .any(|layer| Some(layer.id) == selected && layer.dirty)
    }

    pub(in crate::app) fn remove_layer(self, render: Callback<()>) {
        let (Some(dataset), Some(id)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let annotations = self.contexts.capture().annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsLayerDelete,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer: id,
                },
                &empty,
            );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(_)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    annotations.remove_peer_layer(dataset.clone(), id);
                    self.refresh_peers();
                    annotations.remove_layer(id);
                    self.annotations.select_store(
                        annotations,
                        annotations
                            .layers
                            .get_untracked()
                            .iter()
                            .find(|layer| {
                                (layer.kind == AnnotationLayerKind::Landmark)
                                    == (annotations.editor_active.get_untracked() == 0)
                            })
                            .map(|layer| layer.id),
                    );
                    annotations.remove_style(id);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    annotations.remove_layer_undo(id);
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn add(self, mut annotation: Annotation, render: Callback<()>) {
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(layer_id) = annotations.layer.get_untracked() else {
            annotations.queue_annotation(annotation);
            if annotations.create_inflight() {
                return;
            }
            annotations.change_creation_state(true);
            spawn_local(async move {
                let empty = newvolim_protocol::NoParameters {};
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationsLayerCreate,
                >(
                    identity.origin.as_str(),
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &empty,
                );
                let body = AnnotationLayerCreateRequest {
                    name: format!("manual_{}", js_sys::Date::now() as u64),
                    kind: AnnotationLayerKind::Annotation,
                    coordinate_system: None,
                };
                match match target {
                    Ok(target) => post_route(&target, &body).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(layer) if self.requests.accepts(&identity) => {
                        self.refresh_peers();
                        if self.dataset_id().as_deref() == Some(dataset.as_str()) {
                            self.annotations.select_store(annotations, Some(layer.id));
                            self.set_layer(annotations, &dataset, layer);
                            let queued = annotations.queued();
                            annotations.restore_queued_annotations(Vec::new());
                            for item in queued {
                                self.add(item, render);
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) if self.requests.accepts(&identity) => {
                        self.shell.fail(error.to_string())
                    }
                    Err(_) => {}
                }
                if self.requests.accepts(&identity) {
                    annotations.change_creation_state(false);
                }
            });
            return;
        };
        self.annotations.remember();
        let Some(write_lock) = context_stores.annotation_write_lock(layer_id) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            if annotation.semantic.is_none() {
                annotation.label = annotations.class.get_untracked();
                annotation.object_type = annotations.object_type.get_untracked();
            }
            annotation.dense_region = !matches!(annotation.semantic,Some(newvolim_protocol::AnnotationSemantic::Box3d(_))) && annotations.dense_region.get_untracked()
                && matches!(
                    &annotation.geometry,
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                );
            if matches!(
                &annotation.geometry,
                Geometry::LineString(_) | Geometry::MultiLineString(_)
            ) {
                annotation.stroke_width = annotations.stroke_width.get_untracked();
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsAdd,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer: layer_id,
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &annotation).await,
                Err(error) => Err(error.into()),
            } {
                Ok(stored)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    annotations.add_annotation(layer_id, stored.clone());
                    annotations.dispatch(AnnotationCommand::SelectObject(Some(stored.id)));
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn update(self, annotation: Annotation, render: Callback<()>) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(write_lock) = context_stores.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsUpdate,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                    dataset: dataset.clone(),
                    layer,
                    id: annotation.id,
                },
                &empty,
            );
            match match target {
                Ok(target) => put_route(&target, &annotation).await,
                Err(error) => Err(error.into()),
            } {
                Ok(stored)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    annotations.commit_annotation_edit(layer, stored);
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn delete(self, id: u64, render: Callback<()>) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        self.annotations.remember();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(write_lock) = context_stores.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsDelete,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                    dataset: dataset.clone(),
                    layer,
                    id,
                },
                &empty,
            );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(_)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    annotations.remove_annotation(layer, id);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn undo(self, render: Callback<()>) {
        let Some((layer, rows)) = self.contexts.capture().annotations().undo().last().cloned()
        else {
            return;
        };
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(write_lock) = context_stores.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsStateReplace,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer,
                },
                &empty,
            );
            match match target {
                Ok(target) => put_route(&target, &rows).await,
                Err(error) => Err(error.into()),
            } {
                Ok(updated)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    annotations.pop_undo();
                    self.annotations.select_store(annotations, Some(layer));
                    self.set_layer(annotations, &dataset, updated);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn save_roi(self, render: Callback<()>, update_busy: Callback<()>) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let route = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsSaveRoi,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath { dataset, layer },
                &empty,
            );
            match match route {
                Ok(route) => post_route(&route, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(report) if self.requests.accepts(&identity) => {
                    self.refresh_peers();
                    self.shell.status(format!(
                        "ROI table saved to {}; {} shapes reduced to boxes",
                        report.target, report.flattened
                    ));
                    self.refresh(render, update_busy);
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn import_roi(self, name: String, render: Callback<()>) {
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let annotations = self.contexts.capture().annotations();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let route = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsRoiImport,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetNamePath {
                    dataset: dataset.clone(),
                    name,
                },
                &empty,
            );
            match match route {
                Ok(route) => post_route(&route, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(layer)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    self.annotations.select_store(annotations, Some(layer.id));
                    self.set_layer(annotations, &dataset, layer);
                    debug_assert_eq!(annotations.identity().workspace, identity.workspace);
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn import_geojson(self, text: String, render: Callback<()>) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        self.annotations.remember();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(write_lock) = context_stores.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let route = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsGeojsonImport,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath {
                    dataset: dataset.clone(),
                    layer,
                },
                &empty,
            );
            match match route {
                Ok(route) => put_route_binary(&route, text.into_bytes()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(updated)
                    if self.requests.accepts(&identity)
                        && self.dataset_id().as_deref() == Some(dataset.as_str()) =>
                {
                    self.refresh_peers();
                    self.set_layer(annotations, &dataset, updated);
                    annotations.dispatch(AnnotationCommand::SelectObject(None));
                    self.shell.clear_error();
                    render.run(());
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn action(
        self,
        suffix: String,
        render: Callback<()>,
        update_busy: Callback<()>,
    ) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        self.annotations.remember();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = if suffix == "renest" {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationsRenest,
                >(
                    identity.origin.as_str(),
                    &newvolim_api_contracts::endpoints::DatasetLayerPath { dataset, layer },
                    &empty,
                ) {
                    Ok(route) => post_route(&route, &()).await,
                    Err(error) => Err(error.into()),
                }
            } else if let Some(id) = suffix
                .strip_suffix("/detach")
                .and_then(|id| id.parse::<u64>().ok())
            {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationsDetach,
                >(
                    identity.origin.as_str(),
                    &newvolim_api_contracts::endpoints::DatasetAnnotationPath {
                        dataset,
                        layer,
                        id,
                    },
                    &empty,
                ) {
                    Ok(route) => post_route(&route, &()).await,
                    Err(error) => Err(error.into()),
                }
            } else {
                Err(format!("unknown annotation action: {suffix}").into())
            };
            match result {
                Ok(_) if self.requests.accepts(&identity) => {
                    self.refresh_peers();
                    self.refresh(render, update_busy);
                    self.shell.clear_error();
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn save(self) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.contexts.capture().annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(target) = self
            .contexts
            .capture()
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|item| item.id == layer)
            .map(|item| item.save_target)
        else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let context_stores = self.contexts.capture();
        let annotations = context_stores.annotations();
        let Some(write_lock) = context_stores.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let saved_generation = annotations.layer_edit_generation(layer);
            let empty = newvolim_protocol::NoParameters {};
            let route = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationsSaveTo,
            >(
                identity.origin.as_str(),
                &newvolim_api_contracts::endpoints::DatasetLayerPath { dataset, layer },
                &empty,
            );
            let body = newvolim_protocol::AnnotationSaveTarget { target };
            match match route {
                Ok(route) => post_route(&route, &body).await,
                Err(error) => Err(error.into()),
            } {
                Ok(report) if self.requests.accepts(&identity) => {
                    self.refresh_peers();
                    annotations.mark_layer_saved(layer, saved_generation);
                    self.shell.status(format!(
                        "Saved {} annotations as {} to {}{}",
                        report.rows,
                        report.format,
                        report.target,
                        if report.flattened > 0 {
                            format!("; {} shapes reduced to boxes", report.flattened)
                        } else {
                            String::new()
                        }
                    ));
                    self.shell.clear_error();
                }
                Ok(_) => {}
                Err(error) if self.requests.accepts(&identity) => {
                    self.shell.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }
}
