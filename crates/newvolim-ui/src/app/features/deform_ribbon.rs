//! The Deform ribbon tab: target layer, knot editing, display options and edit history for
//! image layers that carry a `bspline_displacement_v1` field. The editing state itself lives in
//! [`DeformationEditor`]; this module is only its ribbon view.

use crate::app::application::session::Session;
use crate::app::features::deformation::{
    add_axis, add_field, apply_numeric_motion, edit_level, grid_levels, missing_axis, current_layer_id, download_field, editable_layer,
    download_field_with_placement, field_status, grid_operation, pending_grid, redo,
    refit_report, refit_rigid, reset_pivot, resolve_pending_grid, GridOp,
    reset_to_file, routing,
    selection_count, selection_limited, set_selection, undo, zero_field, DeformationEditor,
    Routing, SelectionEdit,
};
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;

/// Instance id of the layer the Deform tools act on: the explicit target if it still exists,
/// otherwise the first visible displaced layer.
fn active_instance(session: Session, editor: DeformationEditor) -> Option<String> {
    let target = editor.target();
    session.resources.workspace().layers.with(|layers| {
        target
            .as_deref()
            .filter(|target| layers.iter().any(|layer| layer.instance_id == *target))
            .map(str::to_owned)
            .or_else(|| editable_layer(layers, None).map(|layer| layer.instance_id.clone()))
    })
}

#[component]
pub(in crate::app) fn DeformTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(editor) = use_context::<DeformationEditor>() else {
        return view! { <span class="capability-unavailable">"Deform is unavailable"</span> }.into_any();
    };
    let instance = move || active_instance(session, editor);
    let layer_id = move || instance().and_then(|instance| current_layer_id(session, &instance));
    let has_field = move || {
        let Some(instance) = instance() else {
            return false;
        };
        session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .any(|layer| layer.instance_id == instance && layer.deformation.is_some())
        })
    };
    let (dx, dy, angle) = (RwSignal::new(0.0_f64), RwSignal::new(0.0_f64), RwSignal::new(0.0_f64));
    let act = move |action: fn(Session, u64)| {
        if let Some(layer_id) = layer_id() {
            action(session, layer_id);
        }
    };
    view! {
        // `display: contents` keeps the ribbon groups laid out as direct children of the ribbon
        // body while giving tests and styles one container for the Deform controls.
        <div class="deformation-controls deform-ribbon" style="display: contents">
            <RibbonGroup label="Layer">
                <select aria-label="Layer to deform" on:change=move |ev| {
                    let value = event_target_value(&ev);
                    editor.set_target((!value.is_empty()).then_some(value));
                }>
                    {move || {
                        let selected = instance();
                        session.resources.workspace().layers.get().into_iter().map(|layer| {
                            let label = if layer.deformation.is_some() {
                                layer.name.clone()
                            } else {
                                format!("{} (no field)", layer.name)
                            };
                            let is_selected = selected.as_deref() == Some(layer.instance_id.as_str());
                            view! { <option value=layer.instance_id.clone() prop:selected=is_selected>{label}</option> }
                        }).collect_view()
                    }}
                </select>
                <button class="plain-button" title="Give this layer a zero displacement field over its extent"
                    disabled=move || session.readonly() || layer_id().is_none() || has_field()
                    on:click=move |_| act(add_field)>"Add field"</button>
            </RibbonGroup>
            <RibbonGroup label="Edit">
                <label title="Drag knots in a pane whose axes are the field's axes. 2D panes follow the pointer; the server 3D view updates on release."><input type="checkbox"
                    prop:checked=move || editor.editing() disabled=move || !has_field()
                    on:change=move |ev| editor.set_editing(event_target_checked(&ev))/>"Edit knots"</label>
            </RibbonGroup>
            <RibbonGroup label="Select">
                <label title="Drag a rectangle to select knots (Shift adds, Ctrl toggles, Esc clears); click a knot to select it">
                    <input type="checkbox" prop:checked=move || editor.select_mode() disabled=move || !has_field()
                        on:change=move |ev| editor.set_select_mode(event_target_checked(&ev))/>"Select"</label>
                {[("All", SelectionEdit::All), ("None", SelectionEdit::None), ("Invert", SelectionEdit::Invert),
                  ("Grow", SelectionEdit::Grow), ("Shrink", SelectionEdit::Shrink)].into_iter().map(|(label, edit)| view! {
                    <button class="plain-button" disabled=move || !has_field()
                        on:click=move |_| set_selection(session, edit)>{label}</button>
                }).collect_view()}
                <span class="ribbon-note deformation-selection-count">{move || format!("{} selected", selection_count(session, editor))}</span>
            </RibbonGroup>
            <RibbonGroup label="Transform">
                <label class="ribbon-number" title="Translation along the field's first axis">"dx"
                    <input type="number" step="10" style="width:5em" aria-label="Move knots dx" prop:value=move || dx.get().to_string()
                        on:change=move |ev| dx.set(event_target_value(&ev).parse().unwrap_or(0.0))/></label>
                <label class="ribbon-number" title="Translation along the field's second axis">"dy"
                    <input type="number" step="10" style="width:5em" aria-label="Move knots dy" prop:value=move || dy.get().to_string()
                        on:change=move |ev| dy.set(event_target_value(&ev).parse().unwrap_or(0.0))/></label>
                <button class="plain-button" disabled=move || selection_count(session, editor) == 0
                    on:click=move |_| apply_numeric_motion(session, [dx.get_untracked(), dy.get_untracked()], 0.0)>"Move"</button>
                <label class="ribbon-number" title="Rotation about the pivot, degrees from the field's first axis towards its second">"angle°"
                    <input type="number" step="1" style="width:4em" aria-label="Rotate knots angle" prop:value=move || angle.get().to_string()
                        on:change=move |ev| angle.set(event_target_value(&ev).parse().unwrap_or(0.0))/></label>
                <button class="plain-button" disabled=move || selection_count(session, editor) == 0
                    on:click=move |_| apply_numeric_motion(session, [0.0, 0.0], angle.get_untracked())>"Rotate"</button>
                <button class="plain-button" title="Put the gizmo back at the selection's centroid (Alt-drag its centre to move it)"
                    on:click=move |_| reset_pivot(editor)>"Reset pivot"</button>
                <span class="ribbon-note deformation-routing" style="font-size:smaller"
                    title="Moving every knot at once moves the whole layer exactly (any angle); otherwise the selected knots move">
                    {move || match routing(session, editor) {
                        Some(Routing::Rigid) => "whole layer",
                        Some(Routing::Knots) => "selected knots",
                        None => "",
                    }}</span>
                {move || selection_limited(editor).map(|fraction| view! {
                    <span class="ribbon-note deformation-clamped" style="color:#e8a33d">
                        {format!("clamped at {:.0}% (fold limit)", 100.0 * fraction)}</span>
                })}
            </RibbonGroup>
            <RibbonGroup label="Grid">
                {[(GridOp::Refine, "Halve the knot spacing; the field is unchanged (exact)"),
                  (GridOp::Coarsen, "Double the knot spacing (least-squares fit); shows the change before applying"),
                  (GridOp::Extend, "Add a zero knot on every side (exact)"),
                  (GridOp::Crop, "Remove the outer knots; shows the change before applying")]
                    .into_iter().map(|(op, title)| view! {
                        <button class="plain-button" title=title disabled=move || !has_field()
                            on:click=move |_| if let Some(id) = layer_id() { grid_operation(session, id, op) }>{op.label()}</button>
                    }).collect_view()}
                <button class="plain-button" title="Add a finer grid (half the spacing) over the selected knots and edit it (exact until its knots move)"
                    disabled=move || !has_field() || selection_count(session, editor) == 0
                    on:click=move |_| if let Some(id) = layer_id() { grid_operation(session, id, GridOp::RefineRegion) }>"Refine region"</button>
                {move || {
                    let grids = instance().map(|instance| grid_levels(session, &instance)).unwrap_or_default();
                    (grids.len() > 1).then(|| view! {
                        <span class="deformation-levels ribbon-note">
                            {grids.into_iter().enumerate().map(|(index, text)| if index == 0 {
                                view! { <span class="deformation-level" data-level="0">{format!("editing: {text}")}</span> }.into_any()
                            } else {
                                let level = index - 1;
                                view! {
                                    <span class="deformation-level" data-level=index.to_string()>
                                        {format!(" | level {index}: {text} ")}
                                        <button class="plain-button" title="Edit this grid (the sum is unchanged)"
                                            on:click=move |_| if let Some(id) = layer_id() { edit_level(session, id, level) }>"Edit"</button>
                                        <button class="plain-button" title="Refit this grid into the edited grid (previewed)"
                                            on:click=move |_| if let Some(id) = layer_id() { grid_operation(session, id, GridOp::MergeLevel(level)) }>"Merge"</button>
                                        <button class="plain-button" title="Remove this grid (previewed)"
                                            on:click=move |_| if let Some(id) = layer_id() { grid_operation(session, id, GridOp::RemoveLevel(level)) }>"Remove"</button>
                                    </span>
                                }.into_any()
                            }).collect_view()}
                        </span>
                    })
                }}
                {move || instance().and_then(|instance| missing_axis(session, &instance)).map(|axis| view! {
                    <button class="plain-button" title=format!("Give the field a {axis} axis: knots along {axis} with a {axis} displacement component (exact: the field is unchanged until a knot moves)")
                        on:click=move |_| if let Some(id) = layer_id() { add_axis(session, id) }>{format!("Add {axis} knots")}</button>
                })}
                {move || instance().and_then(|instance| pending_grid(editor, &instance)).map(|pending| view! {
                    <span class="ribbon-note deformation-pending">{pending.summary()}</span>
                    <button class="plain-button" on:click=move |_| if let Some(id) = layer_id() { resolve_pending_grid(session, id, true) }>"Apply"</button>
                    <button class="plain-button" on:click=move |_| if let Some(id) = layer_id() { resolve_pending_grid(session, id, false) }>"Cancel"</button>
                })}
            </RibbonGroup>
            <RibbonGroup label="Display">
                <label><input type="checkbox" prop:checked=move || editor.show_knots()
                    on:change=move |ev| editor.set_show_knots(event_target_checked(&ev))/>"Knots"</label>
                <label><input type="checkbox" prop:checked=move || editor.show_arrows()
                    on:change=move |ev| editor.set_show_arrows(event_target_checked(&ev))/>"Arrows"</label>
                <label class="ribbon-number" title="Tint warped pixels by |D| (0 = off)">"|D| tint µm"
                    <input type="number" min="0" step="25" style="width:4.5em" aria-label="Displacement tint scale"
                        prop:value=move || editor.tint_um().to_string()
                        on:change=move |ev| {
                            let value = event_target_value(&ev).parse::<f32>().unwrap_or(0.0).max(0.0);
                            editor.set_tint_um(value);
                        }/></label>
                <label class="ribbon-number">"Knot size"
                    <input type="number" min="0.25" max="4" step="0.25" style="width:4em" aria-label="Knot size"
                        prop:value=move || editor.knot_size().to_string()
                        on:change=move |ev| {
                            let value = event_target_value(&ev).parse::<f64>().unwrap_or(1.0).clamp(0.25, 4.0);
                            editor.set_knot_size(value);
                        }/></label>
            </RibbonGroup>
            <RibbonGroup label="History">
                <button class="plain-button" disabled=move || layer_id().is_none_or(|id| !editor.can_undo(session, id))
                    on:click=move |_| act(undo)>"Undo"</button>
                <button class="plain-button" disabled=move || layer_id().is_none_or(|id| !editor.can_redo(session, id))
                    on:click=move |_| act(redo)>"Redo"</button>
                <button class="plain-button" title="Reload the dataset's bspline_displacement_v1 sidecar"
                    disabled=move || !has_field() on:click=move |_| act(reset_to_file)>"Reset to file"</button>
                <button class="plain-button" disabled=move || !has_field() on:click=move |_| act(zero_field)>"Zero"</button>
                <button class="plain-button" title="Download the edited control grid (bspline_displacement_v1)"
                    disabled=move || !has_field() on:click=move |_| act(download_field)>"Download JSON"</button>
                <button class="plain-button" title="Move the rigid part of the displacement (least-squares fit at interior knots) into the layer's placement and keep the rest in the knots. Rarely needed; one undoable step."
                    disabled=move || !has_field() on:click=move |_| act(refit_rigid)>"Refit rigid"</button>
                <button class="plain-button" title="Download the control grid and the layer's rigid placement in one JSON"
                    disabled=move || !has_field() on:click=move |_| act(download_field_with_placement)>"Download + placement"</button>
            </RibbonGroup>
            <RibbonGroup label="Field">
                <span class="ribbon-note">{move || match instance() {
                    Some(instance) => field_status(session, editor, &instance)
                        .map(|status| {
                            let refit = refit_report(editor, &instance);
                            view! {
                                {status.into_compact_view()}
                                {refit.map(|change| view! {
                                    <span class="deformation-refit">{format!("; refit rigid: max change {change:.1} µm")}</span>
                                })}
                            }.into_any()
                        })
                        .unwrap_or_else(|| view! { <span>"No displacement field (Add field creates one)"</span> }.into_any()),
                    None => view! { <span>"No image layer"</span> }.into_any(),
                }}</span>
            </RibbonGroup>
        </div>
    }
    .into_any()
}
