use crate::app::application::session::Session;
use crate::app::core::job_support::format_job_timestamp;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::features::analysis::model::{
    AnalysisHistogramMode, AnalysisLabelPreference, Embedding3dTransform, EmbeddingCanvasTransform,
    EmbeddingProjector, ImageViewState, PlanePaneController,
};
use crate::app::services::analysis_store::AnalysisImageRequestKey;
use crate::app::services::image_view::PendingImageView;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::raw_plane_pipeline::{RawLabelLayer, RawPlaneState};
use crate::app::view::channel_components::{ChannelColorPicker, ContrastRange};
use crate::app::view::metadata_components::metadata_property_text;
use crate::app::view::raw_plane_surface::RawPlaneSurface;
use crate::app::view::workspace_components::format_gate_axis_value;
use crate::transport::collections::collection_object_crop_url;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    ChannelSummary, CollectionColorEncoding, CollectionColumnRole, CollectionColumnScope,
    CollectionColumnType, DatasetImageDescriptor, EmbeddingPoint, EmbeddingSample, LabelSummary,
    LayerChannelSummary, ObjectRef,
};
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;

fn embedding_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
) -> Option<EmbeddingCanvasTransform> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in &sample.points {
        let [x, y] = *point.coordinates.first_chunk::<2>()?;
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        min[0] = min[0].min(x);
        min[1] = min[1].min(y);
        max[0] = max[0].max(x);
        max[1] = max[1].max(y);
    }
    min[0].is_finite().then_some(EmbeddingCanvasTransform {
        min,
        scale: [
            1.0 / (max[0] - min[0]).max(f32::EPSILON),
            1.0 / (max[1] - min[1]).max(f32::EPSILON),
        ],
        size,
    })
}

fn embedding_3d_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
    camera: [f64; 3],
) -> Option<Embedding3dTransform> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let [x, y, z] = *point.coordinates.first_chunk::<3>()?;
        for (axis, value) in [x, y, z].into_iter().enumerate() {
            if value.is_finite() {
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let extent = (0..3)
        .map(|axis| f64::from(max[axis] - min[axis]))
        .fold(f64::EPSILON, f64::max);
    Some(Embedding3dTransform {
        center: std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5),
        scale: size[0].min(size[1]) * 0.78 / extent,
        size,
        camera,
    })
}

fn embedding_projector(
    sample: &EmbeddingSample,
    size: [f64; 2],
    view_3d: bool,
    camera: [f64; 3],
) -> Option<EmbeddingProjector> {
    if view_3d {
        embedding_3d_transform(sample, size, camera).map(EmbeddingProjector::ThreeD)
    } else {
        embedding_transform(sample, size).map(EmbeddingProjector::TwoD)
    }
}

fn draw_embedding_3d_axes(
    context: &web_sys::CanvasRenderingContext2d,
    sample: &EmbeddingSample,
    transform: Embedding3dTransform,
) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let Some(values) = point.coordinates.first_chunk::<3>() else {
            continue;
        };
        for axis in 0..3 {
            if values[axis].is_finite() {
                min[axis] = min[axis].min(values[axis]);
                max[axis] = max[axis].max(values[axis]);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return;
    }
    let Some(origin) = transform.point(&min) else {
        return;
    };
    let colors = ["#ef6a6a", "#72d38b", "#62a9ff"];
    context.set_font("11px system-ui, sans-serif");
    context.set_text_baseline("middle");
    for axis in 0..3 {
        let mut endpoint_values = min;
        endpoint_values[axis] = max[axis];
        let Some(endpoint) = transform.point(&endpoint_values) else {
            continue;
        };
        context.begin_path();
        context.move_to(origin[0], origin[1]);
        context.line_to(endpoint[0], endpoint[1]);
        context.set_stroke_style_str(colors[axis]);
        context.set_line_width(1.4);
        context.stroke();
        let dx = endpoint[0] - origin[0];
        let dy = endpoint[1] - origin[1];
        let length = dx.hypot(dy).max(1.0);
        let normal = [-dy / length, dx / length];
        for tick in 0..=4 {
            let fraction = tick as f64 / 4.0;
            let at = [origin[0] + dx * fraction, origin[1] + dy * fraction];
            context.begin_path();
            context.move_to(at[0] - normal[0] * 3.0, at[1] - normal[1] * 3.0);
            context.line_to(at[0] + normal[0] * 3.0, at[1] + normal[1] * 3.0);
            context.stroke();
            if tick == 0 || tick == 2 || tick == 4 {
                let value = f64::from(min[axis]) + fraction * f64::from(max[axis] - min[axis]);
                context.set_fill_style_str("#c4cad8");
                let _ = context.fill_text(
                    &format_gate_axis_value(value, f64::from(max[axis] - min[axis])),
                    at[0] + normal[0] * 10.0,
                    at[1] + normal[1] * 10.0,
                );
            }
        }
        context.set_fill_style_str(colors[axis]);
        context.set_font("bold 12px system-ui, sans-serif");
        let label = sample
            .coordinate_columns
            .get(axis)
            .map(String::as_str)
            .unwrap_or(["X", "Y", "Z"][axis]);
        let _ = context.fill_text(
            label,
            endpoint[0] + normal[0] * 14.0,
            endpoint[1] + normal[1] * 14.0,
        );
        context.set_font("11px system-ui, sans-serif");
    }
}

fn nearest_embedding_point(
    sample: &EmbeddingSample,
    transform: EmbeddingProjector,
    target: [f64; 2],
) -> Option<(f64, EmbeddingPoint)> {
    sample
        .points
        .iter()
        .filter_map(|point| {
            let at = transform.point(&point.coordinates)?;
            let distance = (at[0] - target[0]).powi(2) + (at[1] - target[1]).powi(2);
            Some((distance, point.clone()))
        })
        .min_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|(distance, _)| *distance <= 144.0)
}

#[component]
pub(super) fn EmbeddingCanvas() -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let hovered = RwSignal::new(None::<EmbeddingPoint>);
    let drag_start = StoredValue::new(None::<[f64; 2]>);
    let drag_additive = StoredValue::new(false);
    let drag_current = RwSignal::new(None::<[f64; 2]>);
    let camera_drag = StoredValue::new(None::<([f64; 2], [f64; 3])>);
    Effect::new(move |_| {
        let sample = session.analysis.embedding.get();
        let selected_points = session.analysis.selected_objects.get();
        let hovered_point = hovered.get();
        let current_drag = drag_current.get();
        let view_3d = session.analysis.embedding_3d.get();
        let camera = session.analysis.embedding_camera.get();
        let _ = session.shell.layout_revision().get();
        let (Some(sample), Some(canvas)) = (sample, canvas_ref.get()) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let size = [rect.width().max(1.0), rect.height().max(1.0)];
        let dpr = window().device_pixel_ratio().max(0.5);
        canvas.set_width((size[0] * dpr).round() as u32);
        canvas.set_height((size[1] * dpr).round() as u32);
        let Some(context) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        let _ = context.scale(dpr, dpr);
        context.set_fill_style_str("#10131a");
        context.fill_rect(0.0, 0.0, size[0], size[1]);
        let Some(transform) = embedding_projector(&sample, size, view_3d, camera) else {
            return;
        };
        let color_range = sample
            .points
            .iter()
            .filter_map(|point| point.color_value)
            .fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], value| {
                [low.min(value), high.max(value)]
            });
        let category_colors = match &sample.color_encoding {
            Some(CollectionColorEncoding::Categorical { categories }) => Some(
                categories
                    .iter()
                    .map(|category| category.color_srgb)
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        };
        // A stable permutation prevents a source that happens to occur later in storage order
        // from systematically painting over every other source. A power-of-two affine
        // permutation is O(n), allocation-free, and remains unchanged while the camera moves.
        let permutation_size = sample.points.len().max(1).next_power_of_two();
        let permutation_mask = permutation_size - 1;
        for slot in 0..permutation_size {
            let index = slot.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) & permutation_mask;
            let Some(point) = sample.points.get(index) else {
                continue;
            };
            let Some(at) = transform.point(&point.coordinates) else {
                continue;
            };
            if let Some(color) = point
                .color_category
                .and_then(|index| category_colors.as_ref()?.get(index as usize))
                .copied()
            {
                context
                    .set_fill_style_str(&format!("rgb({}, {}, {})", color[0], color[1], color[2]));
            } else if let Some(value) = point.color_value.filter(|_| color_range[0].is_finite()) {
                let fraction = ((value - color_range[0])
                    / (color_range[1] - color_range[0]).max(f64::EPSILON))
                .clamp(0.0, 1.0);
                context.set_fill_style_str(&format!(
                    "rgb({:.0}, {:.0}, {:.0})",
                    255.0 * fraction,
                    110.0,
                    255.0 * (1.0 - fraction)
                ));
            } else {
                context.set_fill_style_str("rgba(95, 190, 255, 0.68)");
            }
            context.fill_rect(at[0] - 1.5, at[1] - 1.5, 3.0, 3.0);
        }
        if let EmbeddingProjector::ThreeD(transform_3d) = transform {
            draw_embedding_3d_axes(&context, &sample, transform_3d);
        }
        for (index, selected) in selected_points.iter().enumerate() {
            if let Some(at) = transform.point(&selected.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 7.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str(if index + 1 == selected_points.len() {
                    "#ffffff"
                } else {
                    "#ffd166"
                });
                context.set_line_width(2.5);
                context.stroke();
            }
        }
        if let Some(hovered_point) = hovered_point {
            if let Some(at) = transform.point(&hovered_point.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 5.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#ffdc73");
                context.set_line_width(1.5);
                context.stroke();
            }
        }
        if let (Some(start), Some(current)) = (drag_start.get_value(), current_drag) {
            context.set_stroke_style_str("#ffdc73");
            context.set_line_width(1.5);
            context.stroke_rect(
                start[0].min(current[0]),
                start[1].min(current[1]),
                (current[0] - start[0]).abs(),
                (current[1] - start[1]).abs(),
            );
        }
    });
    let select = move |event: web_sys::PointerEvent| {
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis.embedding_3d.get_untracked(),
            session.analysis.embedding_camera.get_untracked(),
        ) else {
            return;
        };
        let target = [
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ];
        if let Some((distance, point)) = nearest_embedding_point(&sample, transform, target) {
            let _ = distance;
            session
                .analysis_actions
                .select_analysis_point(point, event.shift_key());
        }
    };
    let pointer_position = move |event: &web_sys::PointerEvent| {
        let canvas: web_sys::HtmlCanvasElement = canvas_ref.get_untracked()?.clone();
        let rect = canvas.get_bounding_client_rect();
        Some([
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ])
    };
    let hover = move |event: web_sys::PointerEvent| {
        if let Some((start, initial)) = camera_drag.get_value() {
            let Some(current) = pointer_position(&event) else {
                return;
            };
            session.analysis.apply(
                crate::app::services::analysis_store::AnalysisCommand::MoveCamera([
                    initial[0] + (current[0] - start[0]) * 0.008,
                    (initial[1] + (current[1] - start[1]) * 0.008).clamp(-1.5, 1.5),
                    initial[2],
                ]),
            );
            drag_current.set(Some(current));
            return;
        }
        if drag_start.get_value().is_some() {
            drag_current.set(pointer_position(&event));
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis.embedding_3d.get_untracked(),
            session.analysis.embedding_camera.get_untracked(),
        ) else {
            return;
        };
        hovered.set(
            nearest_embedding_point(
                &sample,
                transform,
                [
                    event.client_x() as f64 - rect.left(),
                    event.client_y() as f64 - rect.top(),
                ],
            )
            .map(|(_, point)| point),
        );
    };
    let pointer_down = move |event: web_sys::PointerEvent| {
        let position = pointer_position(&event);
        drag_current.set(position);
        if session.analysis.embedding_3d.get_untracked() {
            if let Some(position) = position {
                camera_drag.set_value(Some((
                    position,
                    session.analysis.embedding_camera.get_untracked(),
                )));
            }
        } else {
            drag_start.set_value(position);
        }
        drag_additive.set_value(event.shift_key());
        if let Some(target) = event
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(event.pointer_id());
        }
    };
    let pointer_up = move |event: web_sys::PointerEvent| {
        if let Some((start, _)) = camera_drag.get_value() {
            let end = pointer_position(&event).unwrap_or(start);
            camera_drag.set_value(None);
            drag_current.set(None);
            if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
                select(event);
            }
            return;
        }
        let Some(start) = drag_start.get_value() else {
            return;
        };
        let end = pointer_position(&event).unwrap_or(start);
        drag_start.set_value(None);
        drag_current.set(None);
        if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
            select(event);
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis.embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_transform(&sample, [rect.width(), rect.height()]) else {
            return;
        };
        let Some([x_column, y_column]) = sample.coordinate_columns.first_chunk::<2>() else {
            return;
        };
        let first = transform.coordinate(start);
        let second = transform.coordinate(end);
        session.analysis_actions.set_analysis_embedding_rectangle(
            x_column.clone(),
            y_column.clone(),
            [first[0], second[0]],
            [first[1], second[1]],
            drag_additive.get_value(),
        );
    };
    let wheel = move |event: web_sys::WheelEvent| {
        if !session.analysis.embedding_3d.get_untracked() {
            return;
        }
        event.prevent_default();
        let factor = (-event.delta_y() * 0.001).exp();
        let mut camera = session.analysis.embedding_camera.get_untracked();
        camera[2] = (camera[2] * factor).clamp(0.15, 12.0);
        session
            .analysis
            .apply(crate::app::services::analysis_store::AnalysisCommand::MoveCamera(camera));
    };
    view! {
        <div class="embedding-canvas-wrap">
            <canvas class="embedding-canvas" class:three-d=move||session.analysis.embedding_3d.get() node_ref=canvas_ref on:pointerdown=pointer_down on:pointermove=hover on:pointerup=pointer_up on:wheel=wheel on:pointercancel=move |_| { drag_start.set_value(None); camera_drag.set_value(None); drag_current.set(None); } on:pointerleave=move |_| hovered.set(None)></canvas>
            <span class="embedding-count">{move || session.analysis.embedding.get().map(|sample| {
                format!("{} shown of {}", sample.points.len(), sample.total_count)
            }).unwrap_or_default()}</span>
            {move || hovered.get().map(|point| view! { <span class="embedding-hover">{format!("{} · {}", point.object.dataset_id.0, point.object.object_id)}</span> })}
            <span class="embedding-gate-hint">{move||if session.analysis.embedding_3d.get(){"Drag to orbit · wheel zoom"}else{"Drag to gate · Shift keeps other gates"}}</span>
        </div>
    }
}
