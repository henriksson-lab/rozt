//! Native annotations remain attached to their source; display copies are view-local.
//! Annotation capability operations and views.
use super::placement::effective_placement;
use crate::api::{self as api, OrthogonalPlane as Plane};
use crate::api::{LandmarkPosition, LayerChannelSummary};
use crate::app::http_client::get_route;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::session::Session;
use crate::app::view::raw_plane_components::annotation_svg_path;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::qupath::{Annotation, Geometry};
use std::collections::HashMap;
pub(in crate::app) type AnnotationDatasetSource =
    newvolim_api_contracts::endpoints::AnnotationDatasetSource;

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
    fn display_copy_for(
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

#[component]
pub(in crate::app) fn AnnotationSourceControl(landmarks: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <label>{if landmarks {"Landmark source image"} else {"Annotation source image"}}
            <select aria-label=if landmarks {"Landmark source image"} else {"Annotation source image"} on:change=move |e| { if session.activate_annotation_editor(landmarks) { session.switch_annotation_image(event_target_value(&e)); } }>
                {move || session.workspace_store().layers.get().into_iter().map(|l| {
                    let id = l.instance_id.clone();
                    view! { <option value=l.instance_id prop:selected=move || session.editor_target(landmarks).instance == id>{l.dataset_id}</option> }
                }).collect_view()}
            </select>
        </label>
    }
}

#[component]
pub(in crate::app) fn PeerAnnotations(plane: Plane, scale: f64) -> impl IntoView {
    let session = expect_context::<Session>();
    move || {
        let _ = session.annotation_store().visibility.get();
        let active = session.annotation_store().instance.get();
        let images = session.workspace_store().layers.get();
        let sources = session.annotation_store().peers.get();
        let cut = session.workspace_store().crosshair.get()[plane.axes().2] as f64;
        let time = session.workspace_store().timepoint.get() as i32;
        let mut points = Vec::new();
        for image in images
            .iter()
            .filter(|i| i.visible && i.instance_id != active)
        {
            let Some(source) = sources.iter().find(|s| {
                s.dataset_id == image.dataset_id && s.source_revision == image.source_revision
            }) else {
                continue;
            };
            let color = image
                .channels
                .first()
                .map(|c| c.color_srgb)
                .unwrap_or([180, 200, 255]);
            for layer in source
                .layers
                .iter()
                .filter(|l| session.annotation_visible_for(&image.instance_id, l.id, l.visible))
            {
                for native in &layer.annotations {
                    if native.semantic.is_none() {
                        continue;
                    }
                    let is_graph = matches!(
                        native.semantic,
                        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
                    );
                    let Some(mut display) = session.display_copy_for(native.clone(), image) else {
                        continue;
                    };
                    let Some(geometry) = landmark_plane_geometry(
                        &display,
                        plane,
                        cut,
                        time,
                        session.annotation_store().slab.get().max(0.5),
                    ) else {
                        continue;
                    };
                    display.geometry = geometry;
                    points.push((
                        annotation_svg_path(&display.geometry, 6.0 / scale),
                        if is_graph {
                            native.effective_color().unwrap_or(color)
                        } else {
                            color
                        },
                        is_graph,
                        native.name.clone().unwrap_or_else(|| native.id.to_string()),
                        image.instance_id.clone(),
                        layer.id,
                        native.id,
                    ));
                }
            }
        }
        points.into_iter().map(|(path, color, is_graph, name, instance, layer, id)| view! {
            <g><title>{name}</title><path class="annotation-shape" style:pointer-events="stroke" d=path fill="none" stroke=format!("rgb({},{},{})", color[0],color[1],color[2]) stroke-width=(2.0/scale).to_string() stroke-linecap="round" stroke-linejoin="round"
                on:pointerdown=|e: web_sys::PointerEvent| e.stop_propagation()
                on:click=move |e: web_sys::MouseEvent| {
                    e.stop_propagation();
                    if session.activate_annotation_editor(!is_graph) && session.switch_annotation_image(instance.clone()) {
                        session.select_annotation_layer(Some(layer));
                        session.annotation_store().dispatch(AnnotationCommand::SelectObject(Some(id)));
                        session.annotation_store().dispatch(AnnotationCommand::SelectTool(if is_graph { AnnotationTool::Select } else { AnnotationTool::LandmarkSelect }));
                    }
                }/></g>
        }).collect_view()
    }
}

pub(in crate::app) fn landmark_plane_geometry(
    item: &Annotation,
    plane: Plane,
    cut: f64,
    time: i32,
    slab: f64,
) -> Option<Geometry> {
    let mut geometry = item.geometry_in_orthogonal_plane(plane, cut, time, slab)?;
    if matches!(
        item.semantic,
        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
    ) {
        geometry.translate(0.5, 0.5);
        return Some(geometry);
    }
    if item.semantic.is_some() {
        match geometry {
            Geometry::Point(p) => Some(Geometry::Point(p.map(|x| x + 0.5))),
            other => Some(other),
        }
    } else {
        Some(geometry)
    }
}
