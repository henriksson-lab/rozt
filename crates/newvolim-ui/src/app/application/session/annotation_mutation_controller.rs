//! Ordered annotation persistence owned independently of the session composition root.

use super::annotation_controller::AnnotationController;
use super::requests::WorkspaceRequestController;
use super::resources::SessionResources;
use super::shell_controller::SessionShellController;
use crate::api::{AnnotationLayer, AnnotationLayerCreateRequest, AnnotationLayerKind};
use crate::app::services::annotation_store::{AnnotationCommand, AnnotationDomainStore};
use crate::app::services::http_client::{delete_route, get_route, post_route, put_route};
use leptos::prelude::{Callable, Callback, GetUntracked, RwSignal};
use leptos::task::spawn_local;
use newvolim_scene::qupath::{Annotation, Geometry};

#[derive(Clone, Copy)]
pub(in crate::app) struct AnnotationMutationController {
    dataset: RwSignal<Option<String>>,
    resources: SessionResources,
    requests: WorkspaceRequestController,
    annotations: AnnotationController,
    shell: SessionShellController,
}

impl AnnotationMutationController {
    pub(in crate::app) fn new(
        dataset: RwSignal<Option<String>>,
        resources: SessionResources,
        requests: WorkspaceRequestController,
        annotations: AnnotationController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            dataset,
            resources,
            requests,
            annotations,
            shell,
        }
    }

    fn dataset_id(self) -> Option<String> {
        let instance = self.resources.annotations().instance.get_untracked();
        self.resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.instance_id == instance)
            .map(|layer| layer.dataset_id)
            .or_else(|| self.dataset.get_untracked())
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

    pub(in crate::app) fn refresh_peers(self) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let Some(resource_token) = self.resources.begin_request("peer-annotations") else {
            return;
        };
        let annotations = self.resources.annotations();
        let shell = self.shell;
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::api::core::route_target::<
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

    pub(in crate::app) fn add(self, mut annotation: Annotation, render: Callback<()>) {
        let Some(dataset) = self.dataset_id() else {
            return;
        };
        let annotations = self.resources.annotations();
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
                let target = crate::api::core::route_target::<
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
        let Some(write_lock) = self.resources.annotation_write_lock(layer_id) else {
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
            annotation.dense_region = annotations.dense_region.get_untracked()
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
            let target = crate::api::core::route_target::<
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
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::api::core::route_target::<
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
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        self.annotations.remember();
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::api::core::route_target::<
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

    pub(in crate::app) fn save(self) {
        let (Some(dataset), Some(layer)) = (
            self.dataset_id(),
            self.resources.annotations().layer.get_untracked(),
        ) else {
            return;
        };
        let Some(target) = self
            .resources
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
        let annotations = self.resources.annotations();
        let Some(write_lock) = self.resources.annotation_write_lock(layer) else {
            return;
        };
        spawn_local(async move {
            let _write = write_lock.lock().await;
            if !self.requests.accepts(&identity) {
                return;
            }
            let saved_generation = annotations.layer_edit_generation(layer);
            let empty = newvolim_protocol::NoParameters {};
            let route = crate::api::core::route_target::<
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
