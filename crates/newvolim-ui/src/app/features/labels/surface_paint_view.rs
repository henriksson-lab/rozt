//! Compact controls and a transparent interaction overlay; camera rendering stays shared.
use crate::app::services::browser_geometry::{css_display_size, physical_size};
use crate::app::application::session::Session;
use crate::app::features::labels::proofread::{ProofTool, SurfacePaintMode};
use crate::app::services::measurement_store::{MeasurementCommand, ProofreadTransition};
use crate::{ui_capabilities::ToolCapability as AnnotationTool, workspace_presentation::Renderer};
use leptos::prelude::*;
use newvolim_protocol::LabelPaintConflictPolicy;
use wasm_bindgen::JsCast;

#[component]
pub(in crate::app) fn NewPaintLayerControl(session: Session) -> impl IntoView {
    let shown = RwSignal::new(false);
    let name = RwSignal::new("surface_annotation".to_string());
    view! {
        <div class="ribbon-group"><div class="ribbon-group-body">
            <button class="tool-button" disabled=move||session.readonly() title="Create an empty annotation label layer without copying the image" on:click=move|_|shown.update(|v|*v=!*v)>"New layer"</button>
            <Show when=move||shown.get()>
                <input class="surface-layer-name" aria-label="New annotation layer name" prop:value=move||name.get() on:input=move|e|name.set(event_target_value(&e))/>
                <button class="tool-button" disabled=move||session.resources.measurements().proofread().with(|s|s.busy)||name.get().trim().is_empty() on:click=move|_|{session.create_surface_paint_layer(name.get_untracked().trim().to_string());shown.set(false);}>"Create"</button>
            </Show>
        </div><span class="ribbon-group-label">"Annotation"</span></div>
    }
}
#[component]
pub(in crate::app) fn SurfaceBrushControls(session: Session) -> impl IntoView {
    let advanced = RwSignal::new(false);
    let state = session.resources.measurements().proofread();
    view! {
        <div class="ribbon-group"><div class="ribbon-group-body">
            <select aria-label="Surface brush target" title="New creates an annotation; subsequent strokes extend it" on:change=move|e|session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::SurfacePaintModeSet(SurfacePaintMode::from_key(&event_target_value(&e)))))>
                <option value="new" prop:selected=move||state.with(|s|s.surface_paint_mode==SurfacePaintMode::NewObject)>"New object"</option>
                <option value="selected" prop:selected=move||state.with(|s|s.surface_paint_mode==SurfacePaintMode::Selected)>"Selected"</option>
                <option value="sample" prop:selected=move||state.with(|s|s.surface_paint_mode==SurfacePaintMode::Sample)>"Sample"</option>
                <option value="erase" prop:selected=move||state.with(|s|s.surface_paint_mode==SurfacePaintMode::Erase)>"Erase"</option>
            </select>
            <label class="sam-brush-size">"Size"<input type="range" min="2" max="256" step="1" aria-label="Surface brush size" prop:value=move||state.with(|s|s.paint_diameter.to_string()) on:input=move|e|{if let Ok(v)=event_target_value(&e).parse(){session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::BrushDiameterSet(v)));}}/></label>
            <button class="tool-button" aria-expanded=move||advanced.get().to_string() on:click=move|_|advanced.update(|v|*v=!*v)>"Parameters"</button>
            <Show when=move||advanced.get()>
                <input type="number" min="2" max="512" aria-label="Surface brush diameter in pixels" prop:value=move||state.with(|s|s.paint_diameter.to_string()) on:change=move|e|{if let Ok(v)=event_target_value(&e).parse(){session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::BrushDiameterSet(v)));}}/>
                <select aria-label="Surface brush overlap" on:change=move|e|session.resources.measurements().apply(MeasurementCommand::Proofread(ProofreadTransition::PaintConflictSet(if event_target_value(&e)=="preserve"{LabelPaintConflictPolicy::PreserveExisting}else{LabelPaintConflictPolicy::Overwrite})))>
                    <option value="overwrite" prop:selected=move||state.with(|s|s.paint_conflict==LabelPaintConflictPolicy::Overwrite)>"Overwrite"</option>
                    <option value="preserve" prop:selected=move||state.with(|s|s.paint_conflict==LabelPaintConflictPolicy::PreserveExisting)>"Protect objects"</option>
                </select>
            </Show>
        </div><span class="ribbon-group-label">"Surface brush"</span></div>
    }
}

#[component]
pub(in crate::app) fn SurfacePaintInteraction(session: Session) -> impl IntoView {
    use crate::app::application::session::surface_paint::SurfacePaintDraft;
    let active = move || {
        session
            .resources
            .measurements()
            .proofread()
            .with(|s| s.tool == Some(ProofTool::SurfacePaint))
            && session.resources.annotations().tool.get() == AnnotationTool::Select
    };
    let node = NodeRef::<leptos::html::Div>::new();
    let cursor = RwSignal::new(None::<[f64; 2]>);
    let path = RwSignal::new(Vec::<[f64; 2]>::new());
    let draft = StoredValue::new(None::<(SurfacePaintDraft, [f64; 4], [u32; 2])>);
    let down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 || ev.shift_key() {
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        let Some(element) = node.get_untracked() else {
            return;
        };
        let rect = element.get_bounding_client_rect();
        if rect.width() <= 0. || rect.height() <= 0. {
            return;
        }
        let pane: web_sys::HtmlElement = element.clone().unchecked_into();
        let (w, h) = match session.resources.presentation().renderer().get_untracked() {
            Renderer::Server => css_display_size(&pane),
            Renderer::Browser => physical_size(&pane),
        };
        let point = [
            (ev.client_x() as f64 - rect.left()) * w as f64 / rect.width(),
            (ev.client_y() as f64 - rect.top()) * h as f64 / rect.height(),
        ];
        let diameter = session
            .resources
            .measurements()
            .proofread()
            .with_untracked(|s| s.paint_diameter)
            * w as f64
            / rect.width();
        match session.begin_surface_paint(
            [
                point[0].floor().clamp(0., w.saturating_sub(1) as f64) as u32,
                point[1].floor().clamp(0., h.saturating_sub(1) as f64) as u32,
            ],
            [w, h],
            diameter,
        ) {
            Ok(mut stroke) => {
                stroke.request.points = vec![point];
                draft.set_value(Some((
                    stroke,
                    [rect.left(), rect.top(), rect.width(), rect.height()],
                    [w, h],
                )));
                path.set(vec![[
                    ev.client_x() as f64 - rect.left(),
                    ev.client_y() as f64 - rect.top(),
                ]]);
                let _ = element.set_pointer_capture(ev.pointer_id());
            }
            Err(e) => session.proofread.message(e),
        }
    };
    let moved = move |ev: web_sys::PointerEvent| {
        let Some(element) = node.get_untracked() else {
            return;
        };
        let r = element.get_bounding_client_rect();
        cursor.set(Some([
            ev.client_x() as f64 - r.left(),
            ev.client_y() as f64 - r.top(),
        ]));
        if draft.with_value(|d| d.is_none()) {
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        if draft.with_value(|held| {
            held.as_ref()
                .is_some_and(|(d, _, _)| d.request.points.len() >= 4096)
        }) {
            draft.set_value(None);
            path.set(Vec::new());
            session
                .proofread
                .message("Stroke too long; use shorter strokes");
            return;
        }
        draft.update_value(|held| {
            if let Some((d, rect, extent)) = held {
                let point = [
                    (ev.client_x() as f64 - rect[0]) * extent[0] as f64 / rect[2],
                    (ev.client_y() as f64 - rect[1]) * extent[1] as f64 / rect[3],
                ];
                if d.request
                    .points
                    .last()
                    .is_none_or(|p| (p[0] - point[0]).hypot(p[1] - point[1]) >= 0.5)
                    && d.request.points.len() < 4096
                {
                    d.request.points.push(point);
                    path.update(|v| {
                        v.push([
                            ev.client_x() as f64 - rect[0],
                            ev.client_y() as f64 - rect[1],
                        ])
                    });
                }
            }
        });
    };
    let up = move |ev: web_sys::PointerEvent| {
        let held = draft.get_value();
        draft.set_value(None);
        path.set(Vec::new());
        let Some((mut stroke, rect, extent)) = held else {
            return;
        };
        ev.prevent_default();
        ev.stop_propagation();
        if let Some(element) = node.get_untracked() {
            let now = element.get_bounding_client_rect();
            let _ = element.release_pointer_capture(ev.pointer_id());
            if (now.width() - rect[2]).abs() > 0.5
                || (now.height() - rect[3]).abs() > 0.5
                || (now.left() - rect[0]).abs() > 0.5
                || (now.top() - rect[1]).abs() > 0.5
            {
                session
                    .proofread
                    .message("The pane resized; stroke cancelled");
                return;
            }
        }
        let last = [
            (ev.client_x() as f64 - rect[0]) * extent[0] as f64 / rect[2],
            (ev.client_y() as f64 - rect[1]) * extent[1] as f64 / rect[3],
        ];
        if stroke.request.points.len() < 4096 {
            stroke.request.points.push(last);
        }
        session.commit_surface_paint(stroke);
    };
    let cancel = move |_: web_sys::PointerEvent| {
        draft.set_value(None);
        path.set(Vec::new());
    };
    // Orbit/pan without leaving the paint tool: the overlay lets pointer input through.
    let navigate = RwSignal::new(false);
    view! {<Show when=active><div class="surface-paint-interaction" node_ref=node style=move || format!("position:absolute;inset:0;z-index:30;cursor:crosshair;touch-action:none;pointer-events:{}", if navigate.get() { "none" } else { "auto" }) title="Paint surface; Shift-drag pans; the Orbit button switches to orbiting" on:pointerdown=down on:pointermove=moved on:pointerup=up on:pointercancel=cancel on:pointerleave=move|_|cursor.set(None)>
        <button type="button" class="plain-button surface-paint-navigate" class:active=move || navigate.get()
            style="position:absolute;left:8px;top:8px;pointer-events:auto;z-index:31"
            title="Orbit and pan the 3D view instead of painting (click again to paint)"
            on:pointerdown=|ev: web_sys::PointerEvent| ev.stop_propagation()
            on:click=move |_| navigate.update(|value| *value = !*value)>
            {move || if navigate.get() { "Paint" } else { "Orbit" }}</button>
        <svg style="position:absolute;width:100%;height:100%;pointer-events:none;overflow:visible" aria-hidden="true">
            <polyline points={move||path.get().into_iter().map(|p|format!("{},{}",p[0],p[1])).collect::<Vec<_>>().join(" ")} fill="none" stroke="#50d8ff" stroke-opacity="0.3" stroke-width=move||session.resources.measurements().proofread().with(|s|s.paint_diameter).to_string() stroke-linecap="round" stroke-linejoin="round"/>
            {move||cursor.get().map(|p|view!{<circle cx=p[0] cy=p[1] r=move||session.resources.measurements().proofread().with(|s|s.paint_diameter/2.) fill="none" stroke="white" stroke-width="1.5"/>})}
        </svg>
    </div></Show>}
}
