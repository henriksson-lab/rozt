//! Measurement gating and volume views.
use crate::app::view::pane_slot_controls::PaneSlotControls;
use crate::app::application::session::Session;
use crate::app::features::measurements::object_ui_state::{selected_object_id, ObjectUiState};
#[cfg(feature = "ui-pane-gating")]
use crate::app::features::tracking::view::GateScopeControls;
use crate::app::services::browser_geometry::{
    css_display_size, physical_size, VOLUME_WHEEL_ZOOM_FACTOR,
};
use crate::app::view::overlay_components::sam_mask_svg_path;
use crate::app::view::plane_gl_renderer::PlaneGlWorkspace;
use crate::app::view::sidebar_components::BuildPyramidAction;
use crate::app::view::workspace_components::{
    format_gate_axis_value, measurement_lut_color, measurement_lut_gradient,
};
use crate::cube::CubeView;
use crate::measurement_gate::{GateEditorState, MeasurementLut, ObjectDisplayMode};
use crate::plane_mapping::{depth_scale_from_slider, slider_from_depth_scale};
use crate::tracking_state::is_identity_column;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_presentation::{PaneId, Renderer};
use leptos::prelude::*;
use newvolim_protocol::{
    GateClause, GatePlotKind, GatePlotResponse, GateReviewOperation, ObjectPoint,
    TimeSelectionPolicy, TrackStat, TrackingSummary,
};
use wasm_bindgen::prelude::*;

#[cfg(feature = "ui-pane-gating")]
use super::gating_state::gateable_columns;
#[cfg(feature = "ui-pane-gating")]
fn current_polygon_vertices(editor: &GateEditorState) -> Vec<[f64; 2]> {
    let Some(y) = editor.plot.y() else {
        return Vec::new();
    };
    editor
        .gate
        .all
        .iter()
        .find_map(|clause| match clause {
            GateClause::Polygon { polygon }
                if polygon.x == editor.plot.x() && polygon.y.as_str() == y =>
            {
                Some(polygon.vertices.clone())
            }
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(feature = "ui-pane-gating")]
fn gate_pointer_value(
    ev: &web_sys::PointerEvent,
    x_range: [f64; 2],
    y_range: [f64; 2],
) -> Option<[f64; 2]> {
    let element = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = element.get_bounding_client_rect();
    let screen_x = (ev.client_x() as f64 - rect.left()) / rect.width();
    let screen_y = (ev.client_y() as f64 - rect.top()) / rect.height();
    // Data occupies x=10..590 and y=10..290 in the 600 × 300 overlay. Applying the
    // same inset here keeps new vertices directly beneath the pointer at every pane size.
    let x = ((screen_x - 1.0 / 60.0) / (58.0 / 60.0)).clamp(0.0, 1.0);
    let y = (1.0 - (screen_y - 1.0 / 30.0) / (28.0 / 30.0)).clamp(0.0, 1.0);
    Some([
        x_range[0] + x * (x_range[1] - x_range[0]),
        y_range[0] + y * (y_range[1] - y_range[0]),
    ])
}

#[cfg(feature = "ui-pane-gating")]
#[component]
fn GateScatterCanvas(
    response: Option<GatePlotResponse>,
    x_range: [f64; 2],
    y_range: [f64; 2],
    object_name: String,
    lut: MeasurementLut,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let scale = window().device_pixel_ratio().max(0.5);
        let width = rect.width().max(1.0);
        let height = rect.height().max(1.0);
        canvas.set_width((width * scale) as u32);
        canvas.set_height((height * scale) as u32);
        let Some(context) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        let _ = context.scale(scale, scale);
        context.set_fill_style_str("#090b12");
        context.fill_rect(0.0, 0.0, width, height);
        let Some(response) = response.as_ref() else {
            return;
        };
        let selected_id = session
            .resources
            .measurements()
            .object_layers()
            .get()
            .into_iter()
            .find(|layer| layer.summary.name == object_name)
            .and_then(|layer| selected_object_id(&layer));
        // Match the ten-unit inset in the 600 × 300 SVG overlay at every pane size.
        let pad_x = width / 60.0;
        let pad_y = height / 30.0;
        let draw_width = (width - pad_x * 2.0).max(1.0);
        let draw_height = (height - pad_y * 2.0).max(1.0);
        if let Some([columns, rows]) = response.density_size {
            if let (Ok(columns), Ok(rows)) = (usize::try_from(columns), usize::try_from(rows)) {
                if columns != 0 && rows != 0 {
                    let maximum = response.density.iter().copied().max().unwrap_or(1).max(1) as f64;
                    for (index, count) in response
                        .density
                        .iter()
                        .copied()
                        .enumerate()
                        .filter(|(_, count)| *count > 0)
                    {
                        let x = index % columns;
                        let y = index / columns;
                        let opacity = (1.0 + count as f64).ln() / (1.0 + maximum).ln();
                        let density_alpha = if response.color_range.is_some() {
                            0.16
                        } else {
                            0.72
                        };
                        context.set_fill_style_str(&format!(
                            "rgba(54,156,255,{})",
                            opacity * density_alpha
                        ));
                        context.fill_rect(
                            pad_x + x as f64 * draw_width / columns as f64,
                            pad_y + (rows - 1 - y) as f64 * draw_height / rows as f64,
                            draw_width / columns as f64 + 0.5,
                            draw_height / rows as f64 + 0.5,
                        );
                    }
                }
            }
        }
        for point in &response.points {
            let x = pad_x + (point.x - x_range[0]) / (x_range[1] - x_range[0]) * draw_width;
            let y =
                height - pad_y - (point.y - y_range[0]) / (y_range[1] - y_range[0]) * draw_height;
            context.begin_path();
            let _ = context.arc(x, y, 2.0, 0.0, std::f64::consts::TAU);
            let color = response
                .color_range
                .zip(point.color_value)
                .map(|([lo, hi], value)| measurement_lut_color(lut, (value - lo) / (hi - lo)));
            let paint = color
                .map(|[r, g, b]| format!("rgb({r},{g},{b})"))
                .unwrap_or_else(|| {
                    if point.gated {
                        "#ffcf4a"
                    } else {
                        "rgba(154,164,185,.48)"
                    }
                    .into()
                });
            context.set_fill_style_str(&paint);
            context.fill();
            if selected_id == Some(point.id) {
                context.set_stroke_style_str("#fff");
                context.set_line_width(2.0);
                context.stroke();
            }
        }
    });
    view! { <canvas class="gate-scatter-canvas" node_ref=canvas_ref></canvas> }
}

#[cfg(feature = "ui-pane-gating")]
fn select_nearest_gate_point(
    session: Session,
    event: &web_sys::MouseEvent,
    response: &GatePlotResponse,
    object_name: &str,
    x_range: [f64; 2],
    y_range: [f64; 2],
) {
    let Some(target) = event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return;
    };
    let rect = target.get_bounding_client_rect();
    let width = rect.width().max(1.0);
    let height = rect.height().max(1.0);
    let pad_x = width / 60.0;
    let pad_y = height / 30.0;
    let at = [
        event.client_x() as f64 - rect.left(),
        event.client_y() as f64 - rect.top(),
    ];
    let mut closest = None;
    let mut distance = 49.0;
    for point in &response.points {
        let x = pad_x + (point.x - x_range[0]) / (x_range[1] - x_range[0]) * (width - pad_x * 2.0);
        let y = height
            - pad_y
            - (point.y - y_range[0]) / (y_range[1] - y_range[0]) * (height - pad_y * 2.0);
        let candidate = (x - at[0]).powi(2) + (y - at[1]).powi(2);
        if candidate < distance {
            distance = candidate;
            closest = Some(point);
        }
    }
    if let Some(point) = closest {
        session.select_and_centre_object(object_name.to_owned(), point.id, point.centroid);
    }
}

#[cfg(feature = "ui-pane-gating")]
#[component]
pub(in crate::app) fn GatePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let tool = RwSignal::new("rectangle".to_string());
    let polygon_draft = session.resources.measurements().gate_polygon_draft();
    let drag_start = StoredValue::new(None::<[f64; 2]>);
    let drag_moved = StoredValue::new(false);
    let gate_additive = StoredValue::new(false);
    let vertex_drag = StoredValue::new(None::<usize>);
    let range_drag = StoredValue::new(None::<usize>);
    view! {
        <section class="pane gate-pane">
            {move || {
                let tracking = session.resources.features().tracking().get();
                let gateable = session.resources.measurements().object_layers().get().into_iter()
                    .filter(|layer| !gateable_columns(layer, &tracking).is_empty())
                    .map(|layer| layer.summary.name)
                    .collect::<Vec<_>>();
                session.resources.measurements().gate_editor().get().map(|editor| {
                let columns = session.resources.measurements().object_layers().get().into_iter().find(|layer| layer.summary.name == editor.object_name)
                    .map(|layer| gateable_columns(&layer, &tracking)).unwrap_or_default();
                let display_mode = session.resources.measurements().object_layers().get().into_iter().find(|layer| layer.summary.name == editor.object_name)
                    .map(|layer|match layer.display_mode { ObjectDisplayMode::All=>"All", ObjectDisplayMode::Toggled=>"Toggled", ObjectDisplayMode::Gated=>"Gated" }).unwrap_or("All");
                let response = editor.response.clone();
                let plot_kind=editor.plot.kind();
                let plot_x=editor.plot.x().to_owned();
                let plot_y=editor.plot.y().map(str::to_owned);
                let plot_color=editor.plot.color().map(str::to_owned);
                let replace_label = response.as_ref().map(|response|format!("Set toggled = gate ({})",response.matching)).unwrap_or_else(||"Set toggled = gate".into());
                let clauses = editor.gate.all.iter().enumerate().map(|(index,clause)|{
                    let description=match clause { GateClause::Range{range}=>format!("{}: {} to {}",range.column,range.min,range.max), GateClause::Polygon{polygon}=>format!("{} × {}: {}-vertex polygon",polygon.x,polygon.y,polygon.vertices.len()), GateClause::Frame{frame}=>format!("timepoint {} only",frame.t), GateClause::Track{track}=>format!("track {} of {}: {} to {}",track.stat.as_str(),if matches!(track.stat,TrackStat::Length){"detections"}else{track.column.as_str()},track.min,track.max), GateClause::Categories{categories}=>format!("{} · {} hidden groups",categories.column,categories.excluded.len()) };
                    view!{<span class="gate-clause">{description}<button title="Remove gate clause" on:click=move|_|session.gates.remove_clause(index)>"×"</button></span>}
                }).collect_view();
                let x_range = response.as_ref().map(|response| response.x_range).unwrap_or([0.0, 1.0]);
                let y_range = response.as_ref().and_then(|response| response.y_range).unwrap_or([0.0, 1.0]);
                let current_range = editor.gate.all.iter().find_map(|clause| match clause { GateClause::Range { range } if range.column == plot_x => Some([range.min, range.max]), _ => None }).unwrap_or(x_range);
                let plot = if plot_kind == GatePlotKind::Histogram {
                    let max_count = response.as_ref().and_then(|response| response.histogram.iter().map(|bin| bin.count).max()).unwrap_or(1).max(1) as f64;
                    let bars = response.as_ref().map(|response| response.histogram.iter().enumerate().map(|(index, bin)| {
                        let count = bin.count as f64;
                        let x = index as f64 * 600.0 / response.histogram.len() as f64;
                        let width = 600.0 / response.histogram.len() as f64;
                        let height = count / max_count * 280.0;
                        view! { <rect x=x y=290.0-height width=width.max(1.0) height=height class="gate-histogram-bar"/> }
                    }).collect_view()).unwrap_or_default();
                    let range_x = |value: f64| 10.0 + (value - x_range[0]) / (x_range[1] - x_range[0]) * 580.0;
                    let axis_span = x_range[1] - x_range[0];
                    let axis_ticks = (0..=4).map(|index| {
                        let fraction = index as f64 / 4.0;
                        let value = x_range[0] + fraction * axis_span;
                        view! {
                            <span class="gate-axis-tick" style=format!("left:{}%", fraction * 100.0)>
                                {format_gate_axis_value(value, axis_span)}
                            </span>
                        }
                    }).collect_view();
                    view! { <div class="gate-plot"><svg class="gate-histogram" viewBox="0 0 600 300" preserveAspectRatio="none"
                        on:pointerdown=move|ev|{if let Some([value,_])=gate_pointer_value(&ev,x_range,[0.0,1.0]){gate_additive.set_value(ev.shift_key());let end=if(value-current_range[0]).abs()<=(value-current_range[1]).abs(){0}else{1};range_drag.set_value(Some(end));session.gates.set_range(end,value,gate_additive.get_value());if let Some(target)=ev.current_target().and_then(|value|value.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());}}}
                        on:pointermove=move|ev|{if let(Some(end),Some([value,_]))=(range_drag.get_value(),gate_pointer_value(&ev,x_range,[0.0,1.0])){session.gates.set_range(end,value,gate_additive.get_value())}}
                        on:pointerup=move|_|range_drag.set_value(None)
                        on:pointercancel=move|_|range_drag.set_value(None)>
                        {bars}
                        <rect x=range_x(current_range[0]) y="0" width=(range_x(current_range[1])-range_x(current_range[0])).abs() height="300" class="gate-range-selection"/>
                        <line x1=range_x(current_range[0]) x2=range_x(current_range[0]) y1="0" y2="300" class="gate-range-handle"/>
                        <line x1=range_x(current_range[1]) x2=range_x(current_range[1]) y1="0" y2="300" class="gate-range-handle"/>
                        </svg>
                        <div class="gate-axis" aria-label=format!("{} axis from {} to {}", plot_x, x_range[0], x_range[1])>
                            {axis_ticks}
                        </div>
                        <div class="gate-range-inputs"><input type="number" step="any" prop:value=current_range[0].to_string() on:change=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.gates.set_range(0,value,true)}/><span>"to"</span><input type="number" step="any" prop:value=current_range[1].to_string() on:change=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.gates.set_range(1,value,true)}/></div>
                    </div> }.into_any()
                } else {
                    let object_name = editor.object_name.clone();
                    let click_object_name = object_name.clone();
                    let canvas_response = response.clone();
                    let click_response = response.clone();
                    let gate_vertices = current_polygon_vertices(&editor);
                    let gate_path = (!gate_vertices.is_empty()).then(|| gate_vertices.iter().map(|point| format!("{},{}",10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0,290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0)).collect::<Vec<_>>().join(" "));
                    let gate_handles = gate_vertices.iter().enumerate().map(|(index,point)|{
                        let x=10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0;
                        let y=290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0;
                        view!{<button class="gate-vertex-handle" style=format!("left:{}%;top:{}%",x/6.0,y/3.0) aria-label="Move gate corner"
                            on:click=move|ev|ev.stop_propagation()
                            on:pointerdown=move|ev|{ev.stop_propagation();vertex_drag.set_value(Some(index));if let Some(target)=ev.current_target().and_then(|target|target.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());}}/>}
                    }).collect_view();
                    view! { <div class="gate-plot">
                        <div class="gate-tools"><button class:active=move||tool.get()=="rectangle" on:click=move|_|{tool.set("rectangle".into());session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::GateDraftCleared)}>"Rectangle"</button><button class:active=move||tool.get()=="polygon" on:click=move|_|{tool.set("polygon".into());session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::GateDraftCleared)}>"Polygon"</button><button disabled=move||polygon_draft.get().len()<3 on:click=move|_|{session.gates.set_polygon(polygon_draft.get_untracked(),gate_additive.get_value());session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::GateDraftCleared)}>"Finish polygon"</button></div>
                        <div class="gate-scatter-stack"
                            on:click=move |ev| if tool.get_untracked() == "rectangle" && !drag_moved.get_value() {
                                if let Some(response) = click_response.as_ref() {
                                    select_nearest_gate_point(session, &ev, response, &click_object_name, x_range, y_range);
                                }
                            }
                            on:pointerdown=move|ev|if tool.get_untracked()=="rectangle"{gate_additive.set_value(ev.shift_key());drag_moved.set_value(false);drag_start.set_value(gate_pointer_value(&ev,x_range,y_range))}else if let Some(point)=gate_pointer_value(&ev,x_range,y_range){if polygon_draft.get_untracked().is_empty(){gate_additive.set_value(ev.shift_key())}session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::GateDraftPointAdded(point))}
                            on:pointermove=move|ev|if let(Some(index),Some(point))=(vertex_drag.get_value(),gate_pointer_value(&ev,x_range,y_range)){let mut vertices=session.resources.measurements().gate_editor().get_untracked().map(|editor|current_polygon_vertices(&editor)).unwrap_or_default();if let Some(vertex)=vertices.get_mut(index){*vertex=point;session.gates.set_polygon(vertices,true)}}else if let(Some(start),Some(point))=(drag_start.get_value(),gate_pointer_value(&ev,x_range,y_range)){if start!=point{drag_moved.set_value(true)}}
                            on:pointerup=move|ev|if vertex_drag.get_value().is_some(){vertex_drag.set_value(None)}else if tool.get_untracked()=="rectangle"{if let(Some(start),Some(end))=(drag_start.get_value(),gate_pointer_value(&ev,x_range,y_range)){if drag_moved.get_value(){session.gates.set_polygon(vec![[start[0],start[1]],[end[0],start[1]],[end[0],end[1]],[start[0],end[1]]],gate_additive.get_value())}}drag_start.set_value(None)}
                            on:pointercancel=move|_|{vertex_drag.set_value(None);drag_start.set_value(None)}>
                        <GateScatterCanvas response=canvas_response x_range=x_range y_range=y_range object_name=editor.object_name.clone() lut=editor.lut/>
                        <svg class="gate-scatter-overlay" viewBox="0 0 600 300" preserveAspectRatio="none">
                            {gate_path.map(|points|view!{<polygon points=points class="gate-boundary"/>})}
                            {move||{let points=polygon_draft.get().iter().map(|point|format!("{},{}",10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0,290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0)).collect::<Vec<_>>().join(" ");view!{<polyline points=points class="gate-boundary draft"/>}}}
                        </svg>
                        {gate_handles}
                        </div>
                        {response.as_ref().and_then(|response| response.color_range).map(|[lo, hi]| view! {
                            <div class="gate-color-scale" title="Point color range for the selected measurement">
                                <span>{format!("{lo:.3}")}</span>
                                <i style:background=measurement_lut_gradient(editor.lut)></i>
                                <span>{format!("{hi:.3}")}</span>
                            </div>
                        })}
                    </div> }.into_any()
                };
                view! { <div class="gate-editor">
                    <header><div><h3>{format!("Gate · {}",editor.object_name)}</h3>{response.as_ref().map(|response|view!{<span>{format!("{} of {} gated · {} missing · Show {display_mode}",response.matching,response.total,response.missing)}</span>})}</div><button title="Close gate editor" on:click=move|_|session.close_gate_editor()>"×"</button></header>
                    <div class="gate-controls"><label>"Objects"<select on:change=move|ev|session.open_gate_editor(event_target_value(&ev))>{gateable.iter().map(|name|view!{<option value=name.clone() prop:selected=*name==editor.object_name>{name.clone()}</option>}).collect_view()}</select></label><label>"Plot"<select on:change=move|ev|session.gates.set_kind(if event_target_value(&ev)=="scatter"{GatePlotKind::Scatter}else{GatePlotKind::Histogram})><option value="histogram" prop:selected=plot_kind==GatePlotKind::Histogram>"1D histogram"</option><option value="scatter" prop:selected=plot_kind==GatePlotKind::Scatter>"2D scatter"</option></select></label><label>"X"<select on:change=move|ev|session.gates.set_axis(0,event_target_value(&ev))>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=*column==plot_x>{column.clone()}</option>}).collect_view()}</select></label><Show when=move||plot_kind==GatePlotKind::Scatter><label>"Y"<select on:change=move|ev|session.gates.set_axis(1,event_target_value(&ev))>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=plot_y.as_ref()==Some(column)>{column.clone()}</option>}).collect_view()}</select></label><label>"Color"<select on:change=move|ev|session.gates.set_color(event_target_value(&ev))><option value="" prop:selected=plot_color.is_none()>"fixed"</option>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=plot_color.as_ref()==Some(column)>{column.clone()}</option>}).collect_view()}</select></label><label>"LUT"<select disabled=plot_color.is_none() on:change=move|ev|session.gates.set_lut(MeasurementLut::from_id(&event_target_value(&ev)))><option value="viridis" prop:selected=editor.lut==MeasurementLut::Viridis>"Viridis · CVD"</option><option value="cividis" prop:selected=editor.lut==MeasurementLut::Cividis>"Cividis · CVD"</option><option value="magma" prop:selected=editor.lut==MeasurementLut::Magma>"Magma"</option><option value="blue-orange" prop:selected=editor.lut==MeasurementLut::BlueOrange>"Blue–orange · CVD"</option><option value="grayscale" prop:selected=editor.lut==MeasurementLut::Grayscale>"Black–white"</option></select></label></Show></div>
                    <div class="gate-mode-hint">"Drawing replaces the current gate. Hold Shift while starting to add a clause; all clauses must match."</div>
                    <div class="gate-clauses">{clauses}</div>
                    <GateScopeControls object_name=editor.object_name.clone()/>
                    {plot}
                    <Show when=move||editor.loading><div class="gate-loading">"Evaluating gate…"</div></Show>
                    {editor.error.map(|error|view!{<div class="error">{error}</div>})}
                    <div class="gate-actions"><button class="accent-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Replace)>{replace_label}</button><button class="plain-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Include)>"Include gated"</button><button class="plain-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Exclude)>"Exclude gated"</button></div>
                </div> }.into_any()
            }).unwrap_or_else(|| view! {
                <div class="gate-editor gate-empty">
                    <header><div><h3>"Gate measurements"</h3><span>"Choose an object table to begin."</span></div></header>
                    <label>"Objects" <select on:change=move |event| {
                        let name = event_target_value(&event);
                        if !name.is_empty() { session.open_gate_editor(name); }
                    }><option value="">"Select objects…"</option>{gateable.into_iter().map(|name| view! { <option value=name.clone()>{name.clone()}</option> }).collect_view()}</select></label>
                    <Show when=move || session.resources.measurements().object_layers().get().is_empty()><div class="hint">"This dataset has no object measurements."</div></Show>
                </div>
            }.into_any())}}
        </section>
    }
}

#[component]
pub(in crate::app) fn VolumePane(pane_id: PaneId) -> impl IntoView {
    let session = expect_context::<Session>();
    // DOM nodes are owned by this mount. Publishing local NodeRefs replaces any detached node
    // retained by the previous workspace page and gives presentation effects a real remount
    // signal. A process-lifetime NodeRef cannot represent repeated conditional mounts safely.
    let volume_pane = NodeRef::<leptos::html::Div>::new();
    let volume_canvas = NodeRef::<leptos::html::Canvas>::new();
    let volume_server_canvas = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        session
            .resources
            .render()
            .nodes()
            .publish_volume_pane(volume_pane.get());
    });
    Effect::new(move |_| {
        session
            .resources
            .render()
            .nodes()
            .publish_volume_canvas(volume_canvas.get());
    });
    Effect::new(move |_| {
        session
            .resources
            .render()
            .nodes()
            .publish_volume_server_canvas(volume_server_canvas.get());
    });
    let workspace = expect_context::<StoredValue<PlaneGlWorkspace, LocalStorage>>().get_value();
    let surface_layout = workspace.layout_signal();
    let hidden = move || {
        !session
            .resources
            .presentation()
            .view_mode()
            .get()
            .shows_volume()
    };
    let panning = RwSignal::new(false);
    // Rendering and DOM mounting are independent asynchronous state machines. Whenever this pane
    // becomes a real server canvas, converge them: repaint a matching frame that arrived early,
    // or ensure a request exists. Camera interaction must never be the recovery mechanism.
    Effect::new(move |_| {
        let dataset = session.identity.dataset().get();
        let shows_volume = session
            .resources
            .presentation()
            .view_mode()
            .get()
            .shows_volume();
        let renderer = session.resources.presentation().renderer().get();
        let _ = session.resources.workspace().layers.get();
        let _ = session.shell.layout_revision().get();
        let mounted_canvas = session
            .resources
            .render()
            .nodes()
            .volume_server_canvas()
            .get();
        let canvas_mounted = mounted_canvas.is_some();
        if dataset.is_none() || !shows_volume || renderer != Renderer::Server || !canvas_mounted {
            return;
        }
        request_animation_frame(move || {
            let wanted = session
                .render_lifecycle
                .presentation_key(session.current_scientific_scene());
            if session
                .resources
                .render()
                .presentation()
                .presented_key()
                .get_untracked()
                .as_ref()
                == Some(&wanted)
                && mounted_canvas.as_ref().is_some_and(|canvas| {
                    canvas.get_attribute("data-volume-presented").as_deref() == Some("true")
                })
            {
                return;
            }
            if session
                .resources
                .render()
                .presentation()
                .cached_frame()
                .is_some_and(|frame| frame.presentation_key == wanted)
            {
                session.repaint_cached_volume_frame();
            } else if session.active_volume_request_id().is_none() {
                session.request_volume();
            }
        });
    });
    // The boolean records whether this drag began with Shift held: modifiers are sampled at
    // pointer-down so changing keys halfway through a gesture cannot switch orbit into pan.
    let last = StoredValue::new(None::<(i32, i32, bool, i32, i32, bool)>);
    let volume_selection = use_context::<crate::app::features::selection::Selection>();
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        ev.prevent_default();
        panning.set(ev.shift_key());
        last.set_value(Some((
            ev.client_x(),
            ev.client_y(),
            ev.shift_key(),
            ev.client_x(),
            ev.client_y(),
            false,
        )));
        if let Some(target) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some((lx, ly, pan, sx, sy, moved)) = last.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            last.set_value(None);
            return;
        }
        ev.prevent_default();
        let (x, y) = (ev.client_x(), ev.client_y());
        let moved = moved || f64::from(x - sx).hypot(f64::from(y - sy)) >= 4.0;
        last.set_value(Some((x, y, pan, sx, sy, moved)));
        if !moved
            && matches!(
                session.resources.annotations().tool.get_untracked(),
                AnnotationTool::LandmarkPlace | AnnotationTool::LandmarkRelocate
            )
        {
            return;
        }
        if pan {
            session.pan_volume_by(x - lx, y - ly);
        } else {
            session.orbit_by(x - lx, y - ly);
        }
    };
    let on_up = move |ev: web_sys::PointerEvent| {
        let state = last.get_value();
        last.set_value(None);
        panning.set(false);
        let Some((_, _, _, _, _, moved)) = state else {
            return;
        };
        // A click (no drag) with the Pan tool selects what is under the pointer.
        if !moved && session.resources.annotations().tool.get_untracked() == AnnotationTool::Pan {
            if let (Some(selection), Some(pane)) = (
                volume_selection,
                session.resources.render().nodes().volume_pane().get_untracked(),
            ) {
                let rect = pane.get_bounding_client_rect();
                if rect.width() > 0.0 && rect.height() > 0.0 {
                    let (width, height) = match session.resources.presentation().renderer().get_untracked() {
                        Renderer::Server => css_display_size(&pane),
                        Renderer::Browser => physical_size(&pane),
                    };
                    let pixel = [
                        ((ev.client_x() as f64 - rect.left()) * f64::from(width) / rect.width())
                            .floor()
                            .clamp(0.0, f64::from(width.saturating_sub(1))) as u32,
                        ((ev.client_y() as f64 - rect.top()) * f64::from(height) / rect.height())
                            .floor()
                            .clamp(0.0, f64::from(height.saturating_sub(1))) as u32,
                    ];
                    selection.click_volume(pixel, [width, height], ev.shift_key() || ev.ctrl_key() || ev.meta_key());
                }
            }
            return;
        }
        if moved
            || !matches!(
                session.resources.annotations().tool.get_untracked(),
                AnnotationTool::LandmarkPlace | AnnotationTool::LandmarkRelocate
            )
        {
            return;
        }
        let Some(pane) = session
            .resources
            .render()
            .nodes()
            .volume_pane()
            .get_untracked()
        else {
            return;
        };
        let rect = pane.get_bounding_client_rect();
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let (width, height) = match session.resources.presentation().renderer().get_untracked() {
            Renderer::Server => css_display_size(&pane),
            Renderer::Browser => physical_size(&pane),
        };
        let x = ((ev.client_x() as f64 - rect.left()) * f64::from(width) / rect.width())
            .floor()
            .clamp(0.0, f64::from(width.saturating_sub(1))) as u32;
        let y = ((ev.client_y() as f64 - rect.top()) * f64::from(height) / rect.height())
            .floor()
            .clamp(0.0, f64::from(height.saturating_sub(1))) as u32;
        session.request_landmark_surface_pick([x, y], [width, height]);
    };
    let on_cancel = move |_: web_sys::PointerEvent| {
        last.set_value(None);
        panning.set(false);
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        ev.prevent_default();
        // Camera zoom scales eye distance: smaller values bring the volume closer.
        session.zoom_by(if ev.delta_y() < 0.0 {
            1.0 / VOLUME_WHEEL_ZOOM_FACTOR
        } else {
            VOLUME_WHEEL_ZOOM_FACTOR
        });
    };
    view! {
        <div
            class="pane volume"
            data-layout-revision=move || surface_layout.get().map(|layout| layout.revision.to_string()).unwrap_or_default()
            data-surface-backend=move || surface_layout.get().and_then(|layout| layout.pane(pane_id).map(|pane| format!("{:?}", pane.backend))).unwrap_or_default()
            data-surface-rect=move || surface_layout.get().and_then(|layout| layout.pane(pane_id).map(|pane| format!("{},{},{},{}", pane.rect.left, pane.rect.top, pane.rect.width, pane.rect.height))).unwrap_or_default()
            data-browser-render-status=move || format!("{:?}", session.resources.render().browser_status().get())
            class:panning=move || panning.get()
            class:movie-framing=move || session.resources.presentation().movie().get().is_some()
            class:hidden-pane=hidden
            node_ref=volume_pane
            on:pointerdown=on_down
            on:pointermove=on_move
            on:pointerup=on_up
            on:pointercancel=on_cancel
            on:wheel=on_wheel
            on:contextmenu=move |ev: web_sys::MouseEvent| {
                ev.prevent_default();ev.stop_propagation();
                let Some(pane)=session.resources.render().nodes().volume_pane().get_untracked() else{return;};
                let rect=pane.get_bounding_client_rect();
                if rect.width()<=0. || rect.height()<=0. {return;}
                let (width,height)=match session.resources.presentation().renderer().get_untracked() {
                    Renderer::Server=>css_display_size(&pane),Renderer::Browser=>physical_size(&pane),
                };
                let pixel=[((ev.client_x() as f64-rect.left())*width as f64/rect.width()).floor().clamp(0.,width.saturating_sub(1) as f64) as u32,
                    ((ev.client_y() as f64-rect.top())*height as f64/rect.height()).floor().clamp(0.,height.saturating_sub(1) as f64) as u32];
                session.scene_context().open(session,[ev.client_x(),ev.client_y()],pixel,[width,height]);
            }
        >
            <crate::app::features::labels::surface_paint_view::SurfacePaintInteraction session=session/>
            <crate::app::view::box_annotations::BoxVolumeHandles/>
            <crate::app::view::pose_volume_gizmo::PoseVolumeGizmo/>
            <crate::app::features::deformation::DeformVolumeKnots/>
            <crate::app::features::fitting::overlay::FittingVolumeLinks/>
            <canvas class="pane-canvas" node_ref=volume_canvas hidden=move || session.resources.presentation().renderer().get() != Renderer::Browser || session.resources.runtime().volume_unrenderable().get().is_some()></canvas>
            <canvas class="pane-canvas" node_ref=volume_server_canvas hidden=move || session.resources.presentation().renderer().get() != Renderer::Server || session.resources.runtime().volume_unrenderable().get().is_some()></canvas>
            {move || match (session.resources.presentation().renderer().get(), session.resources.render().presentation().presented_key().get()) {
                _ if session.resources.runtime().volume_unrenderable().get().is_some() => view! {
                    <div class="pane-empty pane-unrenderable">
                        <div class="error">{session.resources.runtime().volume_unrenderable().get().unwrap_or_default()}</div>
                        {session.identity.dataset().get().map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                    </div>
                }.into_any(),
                (Renderer::Server, Some(_)) => view! { <span></span> }.into_any(),
                (Renderer::Server, None) => view! { <div class="pane-empty">"waiting for the volume frame…"</div> }.into_any(),
                (Renderer::Browser, _) => view! { <span></span> }.into_any(),
            }}
            {move || session.resources.presentation().movie().get().map(|movie| view! {
                <svg class="movie-frame-boundary"
                    viewBox=format!("0 0 {} {}", movie.default_render.width, movie.default_render.height)
                    preserveAspectRatio="xMidYMid meet" aria-hidden="true">
                    <rect x="1" y="1"
                        width=movie.default_render.width.saturating_sub(2)
                        height=movie.default_render.height.saturating_sub(2)/>
                </svg>
            })}
            {move || session.resources.presentation().movie_frame_scene().get().map(|scene| view! {
                <div class="movie-preview-overlays">
                    {scene.overlays.title.map(|title|view!{<strong class="movie-preview-title">{title}</strong>})}
                    {scene.overlays.timestamp.then(||view!{<span class="movie-preview-time">{format!("T {} · {:.2} s",scene.timepoint,session.resources.presentation().movie_time().get())}</span>})}
                    {scene.overlays.scale_bar.then(||view!{<span class="movie-preview-scale-note">"Scale bar is calibrated in export"</span>})}
                </div>
            })}
            {move || {
                let masks = session.resources.segmentation().propagation_masks().get();
                let status = session.resources.segmentation().propagation().get();
                let shape = session.resources.workspace().voxel_shape.get().unwrap_or([1; 3]);
                if masks.is_empty() || status.is_none() {
                    return view! { <span></span> }.into_any();
                }
                let status = status.unwrap();
                let width = f64::from(shape[0].max(1));
                let height = f64::from(shape[1].max(1));
                let shift_x = width * 0.10;
                let shift_y = height * 0.07;
                let z_span = status.z_end.saturating_sub(status.z_start).max(1) as f64;
                let paths = masks
                    .into_iter()
                    .filter_map(|(_, z, mask)| {
                        let d = sam_mask_svg_path(&mask)?;
                        let depth = f64::from(z.saturating_sub(status.z_start)) / z_span - 0.5;
                        let transform = format!(
                            "translate({} {})",
                            depth * shift_x * 2.0,
                            -depth * shift_y * 2.0
                        );
                        Some(view! {
                            <path d=d transform=transform fill="#52e38c" fill-opacity="0.16"
                                stroke="#74ffac" stroke-opacity="0.72" stroke-width=(width.max(height)/700.0).max(0.5)/>
                        })
                    })
                    .collect_view();
                view! {
                    <div class="sam-volume-preview" title="Temporary volume-wide SAM propagation preview">
                        <svg viewBox=format!("{} {} {} {}", -shift_x, -shift_y, width + shift_x * 2.0, height + shift_y * 2.0)
                            preserveAspectRatio="xMidYMid meet">
                            {paths}
                        </svg>
                        <span>{format!("SAM preview · {}/{} slices", status.available_z.len(), status.total)}</span>
                    </div>
                }.into_any()
            }}
            <details class="pane-menu" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
                <summary title="3D view options" aria-label="3D view options">"…"</summary>
                <div class="pane-menu-popover">
                    <strong>"3D view"</strong>
                    <PaneSlotControls pane=Signal::derive(move || pane_id.0)/>
                    <label title="Keep the 3D camera target at the same point as the linked slice views. Shift-dragging the 3D view turns this off.">
                        <input type="checkbox" prop:checked=move || session.resources.presentation().volume_center_locked().get()
                            on:change=move |ev| session.set_volume_center_locked(event_target_checked(&ev))/>
                        " Lock center to other views"
                    </label>
                    <label title="Reverse the vertical direction used when dragging to rotate the 3D view">
                        <input type="checkbox" prop:checked=move || session.resources.presentation().vertical_orbit_inverted().get()
                            on:change=move |ev| session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::VerticalOrbitInversionChanged(event_target_checked(&ev)))/>
                        " Invert vertical orbit"
                    </label>
                    <label title="Show intensity image volumes while retaining segmentation and object overlays">
                        <input type="checkbox" prop:checked=move || session.resources.presentation().image_volume_visible().get()
                            on:change=move |ev| {
                                session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::ImageVolumeVisibilityChanged(event_target_checked(&ev)));
                                session.resources.measurements().apply(crate::app::services::measurement_store::MeasurementCommand::ObjectMarkerCacheUpdated(None));
                                session.request_volume();
                            }/>
                        " Show image volumes"
                    </label>
                    <label title="Allow the adaptive controller to use lossy WebP while the camera is moving when measured delivery savings repay its encode cost. Settled frames remain lossless.">
                        <input type="checkbox" prop:checked=move || session.resources.presentation().lossy_interactive_volume().get()
                            on:change=move |ev| session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::InteractiveCompressionChanged(event_target_checked(&ev)))/>
                        " Adaptive motion compression"
                    </label>
                    <label class="volume-depth-control"
                        title="How far rays see into the volume before accumulated opacity hides deeper voxels. Larger values see deeper.">
                        <span>"Ray depth"</span>
                        <input
                            aria-label="3D ray depth"
                            type="range"
                            min="-1.30103"
                            max="2"
                            step="0.01"
                            prop:value=move || slider_from_depth_scale(session.resources.runtime().depth_scale().get()).to_string()
                            on:input=move |ev| {
                                if let Ok(position) = event_target_value(&ev).parse::<f32>() {
                                    session.set_depth_scale(depth_scale_from_slider(position));
                                }
                            }
                        />
                    </label>
                    <label class="volume-roll-control"
                        title="Rotate the volume around the axis pointing into the camera.">
                        <span>"Roll"</span>
                        <input
                            aria-label="3D camera roll"
                            type="range"
                            min="-180"
                            max="180"
                            step="1"
                            prop:value=move || session.resources.presentation().camera().get().roll_degrees.to_string()
                            on:input=move |ev| {
                                if let Ok(degrees) = event_target_value(&ev).parse::<f32>() {
                                    session.set_camera_roll(degrees);
                                }
                            }
                        />
                        <output>{move || format!("{:.0}°", session.resources.presentation().camera().get().roll_degrees)}</output>
                    </label>
                    <div class="pane-menu-actions">
                        <button type="button" on:click=move |_| session.copy_view_position(None)>
                            "Copy position"
                        </button>
                        <button type="button" on:click=move |_| session.paste_view_position(None)>
                            "Paste position"
                        </button>
                    </div>
                </div>
            </details>
            <span class="pane-label">"3D"</span>
            <CubePane/>
        </div>
    }
}

/// The orientation box: the volume to its true proportions, the three crosshair planes, and
/// a drag on a plane that scrubs its axis.
#[component]
fn CubePane() -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let hover = RwSignal::new(None::<usize>);
    let drag = StoredValue::new(None::<(usize, f32, (f32, f32))>);

    let view_for = move |canvas: &web_sys::HtmlCanvasElement| {
        let shape = session
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .unwrap_or([1; 3]);
        let rect = canvas.get_bounding_client_rect();
        CubeView::new(
            [shape[0] as f32, shape[1] as f32, shape[2] as f32],
            (rect.width() as f32, rect.height() as f32),
        )
    };
    let cut_fractions = move || {
        let shape = session
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .unwrap_or([1; 3]);
        let c = session.resources.workspace().crosshair.get_untracked();
        [0, 1, 2].map(|axis| (c[axis] as f32 + 0.5) / shape[axis].max(1) as f32)
    };
    let pointer = move |ev: &web_sys::MouseEvent| -> Option<(f32, f32)> {
        let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
        let rect = target.get_bounding_client_rect();
        Some((
            (ev.client_x() as f64 - rect.left()) as f32,
            (ev.client_y() as f64 - rect.top()) as f32,
        ))
    };

    // Redraw whenever the crosshair, shape or hover changes.
    Effect::new(move |_| {
        let _ = (
            session.resources.workspace().crosshair.get(),
            session.resources.workspace().voxel_shape.get(),
            hover.get(),
            session.resources.presentation().view_mode().get(),
            session
                .resources
                .render()
                .presentation()
                .presented_key()
                .get(),
        );
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        draw_cube(
            &canvas,
            &view_for(&canvas),
            cut_fractions(),
            hover.get_untracked(),
            drag.get_value().map(|d| d.0),
        );
    });

    let on_down = move |ev: web_sys::PointerEvent| {
        let Some(canvas) = canvas_ref.get_untracked() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let Some(at) = pointer(&ev) else { return };
        let view = view_for(&canvas);
        let cut = cut_fractions();
        if let Some(axis) = view.pick(cut, at) {
            drag.set_value(Some((axis, cut[axis], at)));
            hover.set(Some(axis));
            let _ = canvas.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some(canvas) = canvas_ref.get_untracked() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let Some(at) = pointer(&ev) else { return };
        let view = view_for(&canvas);
        match drag.get_value() {
            Some((axis, start, from)) => {
                if let Some(fraction) =
                    view.drag_fraction(axis, start, (at.0 - from.0, at.1 - from.1))
                {
                    let shape = session
                        .resources
                        .workspace()
                        .voxel_shape
                        .get_untracked()
                        .unwrap_or([1; 3]);
                    let mut next = session.resources.workspace().crosshair.get_untracked();
                    next[axis] = ((fraction * shape[axis] as f32).floor() as u32)
                        .min(shape[axis].saturating_sub(1));
                    session.move_crosshair(next);
                }
            }
            None => {
                let picked = view.pick(cut_fractions(), at);
                if picked != hover.get_untracked() {
                    hover.set(picked);
                }
                let _ = canvas.set_attribute(
                    "style",
                    if picked.is_some() {
                        "cursor: grab"
                    } else {
                        "cursor: default"
                    },
                );
            }
        }
    };
    let on_up = move |_: web_sys::PointerEvent| {
        drag.set_value(None);
        hover.update(|h| *h = h.take());
    };
    view! {
        <div class="cube-inset" title="Where the three slices cut the volume; drag a plane to scrub its axis" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
            <canvas class="pane-canvas" node_ref=canvas_ref on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up on:pointerleave=move |_| { if drag.get_value().is_none() { hover.set(None) } }></canvas>
        </div>
    }
}

fn draw_cube(
    canvas: &web_sys::HtmlCanvasElement,
    view: &CubeView,
    cut: [f32; 3],
    hover: Option<usize>,
    dragging: Option<usize>,
) {
    let rect = canvas.get_bounding_client_rect();
    let scale = window().device_pixel_ratio().max(0.5);
    let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
    canvas.set_width((w * scale) as u32);
    canvas.set_height((h * scale) as u32);
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    let _ = context.scale(scale, scale);
    context.set_fill_style_str("#0d0d1a");
    context.fill_rect(0.0, 0.0, w, h);

    // Planes back to front, then the wireframe on top.
    let mut order: Vec<(f32, usize)> = (0..3)
        .map(|axis| {
            let mut centre = [0.0; 3];
            centre[axis] = view.cut_coord(axis, cut[axis]);
            (view.depth_of(centre), axis)
        })
        .collect();
    order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let colours = ["233, 69, 96", "84, 200, 120", "80, 140, 255"];
    for (_, axis) in order {
        let active = hover == Some(axis) || dragging == Some(axis);
        let alpha = if active { 0.42 } else { 0.20 };
        let quad = view.plane_quad(axis, cut[axis]);
        context.begin_path();
        context.move_to(quad[0].0 as f64, quad[0].1 as f64);
        for point in &quad[1..] {
            context.line_to(point.0 as f64, point.1 as f64);
        }
        context.close_path();
        context.set_fill_style_str(&format!("rgba({}, {alpha})", colours[axis]));
        context.fill();
        context.set_stroke_style_str(&format!(
            "rgba({}, {})",
            colours[axis],
            if active { 1.0 } else { 0.7 }
        ));
        context.set_line_width(if active { 1.5 } else { 1.0 });
        context.stroke();
    }
    let corners = view.corner_points();
    context.set_stroke_style_str("#7382a8");
    context.set_line_width(1.0);
    context.begin_path();
    for i in 0..8 {
        for axis in 0..3 {
            let j = i ^ (1 << axis);
            if i < j {
                context.move_to(corners[i].1 .0 as f64, corners[i].1 .1 as f64);
                context.line_to(corners[j].1 .0 as f64, corners[j].1 .1 as f64);
            }
        }
    }
    context.stroke();
    // Axis letters at the far end of each axis from the origin corner.
    context.set_fill_style_str("#aaa");
    context.set_font("11px system-ui, sans-serif");
    for (axis, letter) in ["x", "y", "z"].iter().enumerate() {
        let end = corners[1 << axis].1;
        let start = corners[0].1;
        let (x, y) = (
            end.0 + (end.0 - start.0) * 0.06,
            end.1 + (end.1 - start.1) * 0.06,
        );
        let _ = context.fill_text(letter, x as f64, y as f64);
    }
}

/// One crosshair axis as a range input.
pub(in crate::app) fn axis_slider(
    session: Session,
    axis: usize,
    label: &'static str,
    class: &'static str,
    show_value: bool,
) -> impl IntoView {
    let max = move || {
        session
            .resources
            .workspace()
            .voxel_shape
            .get()
            .map(|s| s[axis].saturating_sub(1))
            .unwrap_or(0)
    };
    view! {
        <div class=format!("slider-row {class}")>
            <span>{label}</span>
            <input
                type="range"
                min="0"
                max=move || max().to_string()
                step="1"
                prop:value=move || session.resources.workspace().crosshair.get()[axis].to_string()
                on:input=move |ev| {
                    if let Ok(value) = event_target_value(&ev).parse::<u32>() {
                        let mut next = session.resources.workspace().crosshair.get_untracked();
                        next[axis] = value;
                        session.move_crosshair(next);
                    }
                }
            />
            <Show when=move || show_value>
                <span class="slider-value">{move || format!("{} / {}", session.resources.workspace().crosshair.get()[axis], max())}</span>
            </Show>
        </div>
    }
}

/// The Y slider, docked as a column right of the panes so it never covers one.
#[component]
pub(in crate::app) fn YAxisSlider() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="y-axis-dock">{axis_slider(session, 1, "Y", "y-axis", false)}</div>
    }
}

#[component]
pub(in crate::app) fn AxisSliders() -> impl IntoView {
    let session = expect_context::<Session>();
    let has_time = move || session.resources.workspace().timepoint_count.get() > 1;
    let uses_pane_sliders =
        move || session.resources.presentation().pane_preset().get() == PanePreset::VolumeReview;
    let slider = move |axis: usize, label: &'static str, class: &'static str, show_value: bool| {
        axis_slider(session, axis, label, class, show_value)
    };
    view! {
        <div class="axis-sliders">
            <Show when=has_time>
                <div class="slider-row time-axis">
                    <span>"T"</span>
                    <input
                        aria-label="Timepoint"
                        type="range"
                        min="0"
                        max=move || session.resources.workspace().timepoint_count.get().saturating_sub(1).to_string()
                        step="1"
                        prop:value=move || session.resources.workspace().timepoint.get().to_string()
                        on:input=move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse::<u32>() {
                                session.set_timepoint(value);
                            }
                        }
                    />
                    <span class="slider-value">{move || format!("{} / {}", session.resources.workspace().timepoint.get(), session.resources.workspace().timepoint_count.get().saturating_sub(1))}</span>
                    <select
                        aria-label="Layer time selection"
                        title="How each image layer chooses an acquired stack at the scene time"
                        prop:value=move || match session.resources.runtime().time_selection_policy().get() {
                            TimeSelectionPolicy::Nearest => "nearest",
                            TimeSelectionPolicy::HoldPrevious => "holdPrevious",
                            TimeSelectionPolicy::ExactOrHide => "exactOrHide",
                        }
                        on:change=move |ev| {
                            let policy = match event_target_value(&ev).as_str() {
                                "holdPrevious" => TimeSelectionPolicy::HoldPrevious,
                                "exactOrHide" => TimeSelectionPolicy::ExactOrHide,
                                _ => TimeSelectionPolicy::Nearest,
                            };
                            session.set_time_selection_policy(policy);
                        }
                    >
                        <option value="nearest">"Nearest acquisition"</option>
                        <option value="holdPrevious">"Hold previous"</option>
                        <option value="exactOrHide">"Exact or hide"</option>
                    </select>
                </div>
            </Show>
            <Show when=move || !uses_pane_sliders()>
                {slider(0, "X", "x-axis", false)}
                <Show when=move || session.resources.workspace().voxel_shape.get().is_some_and(|shape| shape[2] > 1)>
                    {slider(2, "Z", "z-axis", true)}
                </Show>
            </Show>
        </div>
    }
}
