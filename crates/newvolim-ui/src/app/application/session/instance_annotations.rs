use super::Session;
use crate::api::{self as api, LandmarkPosition, LayerChannelSummary, OrthogonalPlane as Plane};
use crate::app::features::annotations::instance_annotations::AnnotationDatasetSource;
use crate::app::features::annotations::placement::effective_placement;
use crate::app::http_client::get_route;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::qupath::{Annotation, Geometry};
use std::collections::HashMap;
impl Session {
    pub(in crate::app) fn annotation_visible_for(
        self,
        instance: &str,
        layer: u64,
        default: bool,
    ) -> bool {
        self.annotation_store()
            .visibility
            .get_untracked()
            .get(&format!("annotation:{instance}:{layer}"))
            .copied()
            .unwrap_or(default)
    }
    pub(in crate::app) fn annotation_image(self) -> Option<LayerChannelSummary> {
        let instance = self.annotation_store().instance.get_untracked();
        self.workspace_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.instance_id == instance)
    }
    pub(in crate::app) fn annotation_dataset_id(self) -> Option<String> {
        self.annotation_image()
            .map(|l| l.dataset_id)
            .or_else(|| self.dataset.get_untracked())
    }
    pub(in crate::app) fn refresh_peer_annotations(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(resource_token) = self.begin_workspace_resource("peer-annotations") else {
            return;
        };
        let annotations = self.annotation_store();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::AnnotationsInstanceSources>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                    &empty,
                );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(sources)
                    if self.accepts_workspace_resource(
                        &request_identity,
                        "peer-annotations",
                        resource_token,
                    ) =>
                {
                    annotations.refresh_peer_sources(sources.sources)
                }
                Ok(_) => {}
                Err(e)
                    if self.accepts_workspace_resource(
                        &request_identity,
                        "peer-annotations",
                        resource_token,
                    ) =>
                {
                    self.fail(e.to_string())
                }
                Err(_) => {}
            }
        });
    }
    pub(in crate::app) fn annotation_pointer_xyz(self, plane: Plane, uv: [f64; 2]) -> [f64; 3] {
        let cut = self.workspace_store().crosshair.get_untracked()[plane.axes().2] as f64;
        let mut reference_xyz = plane.frame().plane_to_xyz(uv, cut);
        let (h, v, _) = plane.axes();
        reference_xyz[h] -= 0.5;
        reference_xyz[v] -= 0.5;
        let layers = self.workspace_store().layers.get_untracked();
        let Some(reference) = layers.iter().find(|l| l.layer_id == 0) else {
            return reference_xyz;
        };
        self.annotation_image().map_or(reference_xyz, |owner| {
            owner
                .transform
                .world_to_voxel(reference.transform.voxel_to_world(reference_xyz))
        })
    }
    pub(in crate::app) fn display_copy_for(
        self,
        mut item: Annotation,
        image: &LayerChannelSummary,
    ) -> Option<Annotation> {
        if !image.visible {
            return None;
        }
        let reference = self
            .workspace_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == 0)?;
        if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = item.semantic.as_mut() {
            if graph.coordinate_system.dataset_id != image.dataset_id
                || graph.coordinate_system.source_revision != image.source_revision
            {
                return None;
            }
            *graph = graph.mapped_positions(|p| {
                reference
                    .transform
                    .world_to_voxel(image.transform.voxel_to_world(p))
            });
        } else if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
            item.semantic.as_mut()
        {
            if let LandmarkPosition::D2 { coordinates } = landmark.position {
                if image.layer_id != 0 || !effective_placement(image).is_identity() {
                    landmark.position = LandmarkPosition::D3 {
                        coordinates: [coordinates[0], coordinates[1], 0.],
                    };
                }
            }
            if let LandmarkPosition::D3 { coordinates } = &mut landmark.position {
                *coordinates = reference
                    .transform
                    .world_to_voxel(image.transform.voxel_to_world(*coordinates));
                // The SVG canvas addresses pixel edges. Keep cut coordinates in voxel centres.
            }
        } else if image.layer_id != 0 || !effective_placement(image).is_identity() {
            // Arbitrary oblique ROI contours are rendered by the 3D scene overlay, not as an
            // incorrect unrotated 2D path. Typed 3D landmarks work in every plane below.
            return None;
        }
        Some(item)
    }
    pub(in crate::app) fn annotation_display_copy(self, item: Annotation) -> Option<Annotation> {
        self.display_copy_for(item, &self.annotation_image()?)
    }
    pub(in crate::app) fn switch_annotation_image(self, instance: String) -> bool {
        if self.annotation_store().create_inflight() {
            self.fail("Wait for the annotation layer to finish loading before switching source");
            return false;
        }
        self.annotation_store().bump_landmark_pick_generation();
        self.annotation_store().change_landmark_pick_state(false);
        self.preserve_annotation_source();
        self.annotation_store().select_instance(instance.clone());
        let native = self
            .workspace_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.instance_id == instance)
            .and_then(|image| {
                self.annotation_store()
                    .peers
                    .get_untracked()
                    .into_iter()
                    .find(|s| s.dataset_id == image.dataset_id)
            })
            .map(|source| source.layers)
            .unwrap_or_default();
        self.annotation_store().load_layers(
            native
                .into_iter()
                .map(|mut l| {
                    l.visible = self.annotation_visible_for(&instance, l.id, l.visible);
                    l
                })
                .collect(),
        );
        self.annotation_store().restore_styles(HashMap::new());
        self.annotation_store().restore_undo_history(Vec::new());
        self.annotation_store().select_layer(None);
        self.annotation_store()
            .dispatch(AnnotationCommand::SelectObject(None));
        self.refresh_annotations();
        true
    }
}
