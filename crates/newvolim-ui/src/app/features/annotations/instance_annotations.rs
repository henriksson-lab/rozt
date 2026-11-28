//! Native annotations remain attached to their source; display copies are view-local.
//! Annotation capability operations and views.
use super::placement::effective_placement;
use crate::app::application::session::Session;
use crate::app::core::annotation_geometry::annotation_svg_path;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{LandmarkPosition, LayerChannelSummary};
use newvolim_scene::authoring::{Annotation, AnnotationContentKind, Geometry};
use std::collections::HashMap;
pub(in crate::app) type AnnotationDatasetSource =
    newvolim_api_contracts::endpoints::AnnotationDatasetSource;

#[component]
pub(in crate::app) fn AnnotationSourceControl(landmarks: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <label>{if landmarks {"Landmark source image"} else {"Annotation source image"}}
            <select aria-label=if landmarks {"Landmark source image"} else {"Annotation source image"} on:change=move |e| { if session.activate_annotation_editor(landmarks) { session.switch_annotation_image(event_target_value(&e)); } }>
                {move || session.resources.workspace().layers.get().into_iter().map(|l| {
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
        let _ = session.resources.annotations().visibility.get();
        let active = session.resources.annotations().instance.get();
        let images = session.resources.workspace().layers.get();
        let sources = session.resources.annotations().peers.get();
        let cut = session.resources.workspace().crosshair.get()[plane.axes().2] as f64;
        let time = session.resources.workspace().timepoint.get() as i32;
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
                    let content_kind = native.content().kind();
                    if content_kind == AnnotationContentKind::Geometry {
                        continue;
                    }
                    let is_graph = content_kind == AnnotationContentKind::Graph || content_kind == AnnotationContentKind::Box3d;
                    let box_geometry=if let Some(newvolim_protocol::AnnotationSemantic::Box3d(b))=&native.semantic {
                        if native.plane.t!=time {continue;}
                        session.box_slice_geometry_for(b,image,plane,cut)
                    } else {None};
                    let Some(mut display) = (if box_geometry.is_some(){Some(native.clone())}else{session.display_copy_for(native.clone(), image)}) else {
                        continue;
                    };
                    let Some(geometry) = box_geometry.or_else(||landmark_plane_geometry(
                        &display,
                        plane,
                        cut,
                        time,
                        session.resources.annotations().slab.get().max(0.5),
                    )) else {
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
            <g><title>{name}</title><path class="annotation-shape" style:pointer-events=move || if session.resources.annotations().tool.get() == AnnotationTool::Pan { "none" } else { "stroke" } d=path fill="none" stroke=format!("rgb({},{},{})", color[0],color[1],color[2]) stroke-width=(2.0/scale).to_string() stroke-linecap="round" stroke-linejoin="round"
                on:pointerdown=|e: web_sys::PointerEvent| e.stop_propagation()
                on:click=move |e: web_sys::MouseEvent| {
                    e.stop_propagation();
                    if session.activate_annotation_editor(!is_graph) && session.switch_annotation_image(instance.clone()) {
                        session.annotations.select_layer(Some(layer));
                        session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id)));
                        session.resources.annotations().dispatch(AnnotationCommand::SelectTool(if is_graph { AnnotationTool::Select } else { AnnotationTool::LandmarkSelect }));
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
    let content_kind = item.content().kind();
    if content_kind == AnnotationContentKind::Graph {
        geometry.translate(0.5, 0.5);
        return Some(geometry);
    }
    if content_kind == AnnotationContentKind::Landmark {
        match geometry {
            Geometry::Point(p) => Some(Geometry::Point(p.map(|x| x + 0.5))),
            other => Some(other),
        }
    } else {
        Some(geometry)
    }
}
