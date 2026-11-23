//! The Deform ribbon tab: target layer, knot editing, display options and edit history for
//! image layers that carry a `bspline_displacement_v1` field. The editing state itself lives in
//! [`DeformationEditor`]; this module is only its ribbon view.

use crate::app::application::session::Session;
use crate::app::features::deformation::{
    add_field, apply_numeric_motion, current_layer_id, download_field, editable_layer,
    download_field_with_placement, field_status, redo, reset_pivot, reset_to_file, routing,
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

/// The active layer's canonical rigid placement as text: translation and rotation (axis, angle).
fn placement_readout(session: Session, editor: DeformationEditor) -> Option<String> {
    let instance = active_instance(session, editor)?;
    session.resources.workspace().layers.with(|layers| {
        let layer = layers.iter().find(|layer| layer.instance_id == instance)?;
        let pose = layer.canonical_placement();
        let [x, y, z, w] = pose.rotation_xyzw;
        let angle = 2.0 * w.clamp(-1.0, 1.0).acos().to_degrees();
        let norm = (x * x + y * y + z * z).sqrt();
        let axis = if norm > 1e-12 { [x / norm, y / norm, z / norm] } else { [0.0, 0.0, 1.0] };
        let t = pose.translation_xyz;
        Some(format!(
            "placement t = ({:.1}, {:.1}, {:.1}), {:.2}° about ({:.2}, {:.2}, {:.2})",
            t[0], t[1], t[2], angle, axis[0], axis[1], axis[2]
        ))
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
                <label title="The gizmo acts on the whole layer: motions go to its rigid placement (exact at any angle; the field is unchanged in the layer frame). Selecting all knots does the same.">
                    <input type="checkbox" prop:checked=move || editor.whole_layer() disabled=move || !has_field()
                        on:change=move |ev| editor.set_whole_layer(event_target_checked(&ev))/>"Whole layer"</label>
                <label title="Hide the rigid placement readout and work as if there were only knots">
                    <input type="checkbox" prop:checked=move || editor.hide_rigid()
                        on:change=move |ev| editor.set_hide_rigid(event_target_checked(&ev))/>"Hide rigid"</label>
                <span class="ribbon-note deformation-routing">{move || match routing(session, editor) {
                    Some(Routing::Rigid) => "Routing: rigid (whole layer)",
                    Some(Routing::Knots) => "Routing: knots",
                    None => "Routing: none selected",
                }}</span>
                {move || (!editor.hide_rigid()).then(|| placement_readout(session, editor)).flatten().map(|text| view! {
                    <span class="ribbon-note deformation-placement">{text}</span>
                })}
                {move || selection_limited(editor).map(|fraction| view! {
                    <span class="ribbon-note deformation-clamped" style="color:#e8a33d">
                        {format!("clamped at {:.0}% (fold limit)", 100.0 * fraction)}</span>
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
                <button class="plain-button" title="Download the control grid and the layer's rigid placement in one JSON"
                    disabled=move || !has_field() on:click=move |_| act(download_field_with_placement)>"Download + placement"</button>
            </RibbonGroup>
            <RibbonGroup label="Field">
                <span class="ribbon-note">{move || match instance() {
                    Some(instance) => field_status(session, editor, &instance)
                        .map(|status| status.into_compact_view())
                        .unwrap_or_else(|| view! { <span>"No displacement field (Add field creates one)"</span> }.into_any()),
                    None => view! { <span>"No image layer"</span> }.into_any(),
                }}</span>
            </RibbonGroup>
        </div>
    }
    .into_any()
}
