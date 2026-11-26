//! The Deform ribbon tab: target layer, knot editing, display options and edit history for
//! image layers that carry a `bspline_displacement_v1` field. The editing state itself lives in
//! [`DeformationEditor`]; this module is only its ribbon view.

use crate::app::application::session::Session;
use crate::app::features::deformation::{
    add_axis, add_field, current_layer_id, download_field, download_field_with_placement,
    edit_level, editable_layer, field_status, grid_levels, grid_operation, missing_axis,
    pending_grid, pivot_is_custom, redo, refit_report, refit_rigid, reset_pivot, reset_to_file,
    resolve_pending_grid, rotate_selection, routing, selection_count, set_selection, undo,
    zero_field, DeformationEditor, GridOp, Routing, SelectionEdit,
};
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;

/// A compact action menu: a `<select>` whose first option is the menu label; picking an entry
/// runs `on_pick(value)` and shows the label again. Options are `(value, text, enabled)`.
#[component]
fn RibbonMenu<F, P>(
    label: &'static str,
    title: &'static str,
    #[prop(into)] disabled: Signal<bool>,
    options: F,
    on_pick: P,
) -> impl IntoView
where
    F: Fn() -> Vec<(String, String, bool)> + Send + Sync + 'static,
    P: Fn(String) + 'static,
{
    view! {
        <select class="ribbon-menu" aria-label=label title=title disabled=move || disabled.get()
            on:change=move |ev| {
                let value = event_target_value(&ev);
                let select = event_target::<web_sys::HtmlSelectElement>(&ev);
                select.set_value("");
                // A focused menu would turn letter keys (A, G, R) into type-ahead picks.
                let _ = select.blur();
                if !value.is_empty() {
                    on_pick(value);
                }
            }>
            <option value="" selected>{format!("{label} ▾")}</option>
            {move || options().into_iter().map(|(value, text, enabled)| view! {
                <option value=value disabled=!enabled>{text}</option>
            }).collect_view()}
        </select>
    }
}

fn entry(value: &str, text: impl Into<String>, enabled: bool) -> (String, String, bool) {
    (value.to_owned(), text.into(), enabled)
}

fn check(on: bool, text: &str) -> String {
    format!("{} {text}", if on { "✓" } else { "\u{2003}" })
}

/// Instance id of the selected image layer, which the Deform tools act on: the explicit target
/// (set by clicking a layer card or choosing it here) if it still exists, otherwise the first
/// visible displaced layer, otherwise the first layer.
pub(in crate::app) fn active_instance(session: Session, editor: DeformationEditor) -> Option<String> {
    let target = editor.target();
    session.resources.workspace().layers.with(|layers| {
        target
            .as_deref()
            .filter(|target| layers.iter().any(|layer| layer.instance_id == *target))
            .map(str::to_owned)
            .or_else(|| editable_layer(layers, None).map(|layer| layer.instance_id.clone()))
            .or_else(|| layers.first().map(|layer| layer.instance_id.clone()))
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
    let custom_angle = RwSignal::new(None::<f64>);
    let act = move |action: fn(Session, u64)| {
        if let Some(layer_id) = layer_id() {
            action(session, layer_id);
        }
    };
    let no_field = Signal::derive(move || !has_field());
    let count = move || selection_count(session, editor);
    view! {
        // `display: contents` keeps the ribbon groups laid out as direct children of the ribbon
        // body while giving tests and styles one container for the Deform controls.
        <div class="deformation-controls deform-ribbon" style="display: contents">
            <RibbonGroup label="Selected layer">
                <select class="deform-layer-select" aria-label="Layer to deform" title="Image layer the Deform tools act on (click a layer card to select it)" style="max-width:15em" on:change=move |ev| {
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
                {move || (!(has_field() || layer_id().is_none())).then(|| view! {
                    <button class="plain-button" title="Give this layer a zero displacement field over its extent"
                        disabled=move || session.readonly() on:click=move |_| act(add_field)>"Add field"</button>
                })}
            </RibbonGroup>
            <crate::app::features::annotations::placement::PlacementRibbon instance=Signal::derive(instance)/>
            <RibbonGroup label="Edit">
                <label class="ribbon-check" title="Show knot handles and edit them. Click selects (Shift adds, Ctrl toggles), drag a knot moves the selection, drag on empty space draws a selection rectangle, A = all, Alt+A or Esc = none, G / R = move / rotate, Ctrl+Z = undo">
                    <input type="checkbox" aria-label="Edit knots"
                        prop:checked=move || editor.editing() disabled=move || !has_field()
                        on:change=move |ev| editor.set_editing(event_target_checked(&ev))/>"Edit knots"</label>
                <RibbonMenu label="Select" title="Select knots (A = all, Alt+A or Esc = none)" disabled=no_field
                    options=move || {
                        let any = count() > 0;
                        vec![
                            entry("all", "All (A)", true),
                            entry("none", "None (Alt+A, Esc)", any),
                            entry("invert", "Invert", true),
                            entry("grow", "Grow", any),
                            entry("shrink", "Shrink", any),
                            entry("z", "Extend through all z layers", any),
                            entry("y", "Extend through all y layers", any),
                            entry("x", "Extend through all x layers", any),
                        ]
                    }
                    on_pick=move |value: String| {
                        let edit = match value.as_str() {
                            "all" => SelectionEdit::All,
                            "none" => SelectionEdit::None,
                            "invert" => SelectionEdit::Invert,
                            "grow" => SelectionEdit::Grow,
                            "shrink" => SelectionEdit::Shrink,
                            "x" => SelectionEdit::AllLayers(0),
                            "y" => SelectionEdit::AllLayers(1),
                            _ => SelectionEdit::AllLayers(2),
                        };
                        set_selection(session, edit);
                    }/>
                <span class="ribbon-note deformation-selection-count"
                    title="Selecting every knot moves the whole layer exactly (any angle); otherwise the selected knots move">
                    {move || {
                        let n = count();
                        let whole = matches!(routing(session, editor), Some(Routing::Rigid));
                        match n {
                            0 => "no knots selected".to_owned(),
                            1 => "1 knot selected".to_owned(),
                            n if whole => format!("{n} knots (whole layer)"),
                            n => format!("{n} knots selected"),
                        }
                    }}</span>
            </RibbonGroup>
            <RibbonGroup label="Transform">
                <RibbonMenu label="Rotate" title="Rotate the selection about the rotation centre, counter-clockwise in the last pane the pointer was over (XY by default)"
                    disabled=Signal::derive(move || count() == 0)
                    options=move || ["+90", "-90", "180", "+45", "-45", "+15", "-15", "+5", "-5"]
                        .into_iter().map(|angle| entry(angle, format!("{angle}°"), true))
                        .chain([entry("custom", "Custom…", true)]).collect()
                    on_pick=move |value: String| {
                        if value == "custom" {
                            custom_angle.set(Some(custom_angle.get_untracked().unwrap_or(10.0)));
                        } else if let Ok(angle) = value.parse::<f64>() {
                            rotate_selection(session, angle);
                        }
                    }/>
                {move || custom_angle.get().map(|angle| view! {
                    <label class="ribbon-number">
                        <input type="number" step="1" aria-label="Custom rotation degrees" style="width:4em"
                            prop:value=angle.to_string()
                            on:change=move |ev| custom_angle.set(Some(event_target_value(&ev).parse().unwrap_or(0.0)))/>"°"</label>
                    <button class="plain-button" on:click=move |_| {
                        if let Some(angle) = custom_angle.get_untracked() {
                            rotate_selection(session, angle);
                        }
                        custom_angle.set(None);
                    }>"Rotate"</button>
                })}
                <label class="ribbon-number" title="Proportional editing: unselected knots within this many knot spacings move along, with a smooth falloff (0 = off). Larger radii keep the field smooth, so moves go further before the fold limit.">
                    "Falloff"
                    <input type="number" min="0" max="8" step="0.5" style="width:3.5em" aria-label="Proportional editing radius"
                        prop:value=move || editor.falloff().to_string()
                        on:change=move |ev| editor.set_falloff(event_target_value(&ev).parse().unwrap_or(0.0))/></label>
                <button class="plain-button deformation-pivot"
                    title="Rotation centre (the cross in the gizmo): the selection centre unless moved. Alt-drag the gizmo centre to move it; click here to put it back."
                    disabled=move || !pivot_is_custom(editor)
                    on:click=move |_| reset_pivot(editor)>
                    {move || if pivot_is_custom(editor) { "Pivot: custom ⟲" } else { "Pivot: selection centre" }}</button>
                {move || editor.limited().map(|fraction| view! {
                    <span class="ribbon-note deformation-clamped" style="color:#e8a33d"
                        title="The fold limit stopped the motion; a larger falloff radius or a finer grid allows larger local moves">
                        {format!("clamped at {:.0}% (fold limit)", 100.0 * fraction)}</span>
                })}
            </RibbonGroup>
            <RibbonGroup label="Grid">
                <RibbonMenu label="Grid" title="Change the control grid" disabled=no_field
                    options=move || {
                        let selected = count() > 0;
                        let mut items = vec![
                            entry("refine", "Refine ×2 (exact)", true),
                            entry("coarsen", "Coarsen ×2 (preview)", true),
                            entry("region", "Refine region (selected knots)", selected),
                            entry("extend", "Extend by one knot (exact)", true),
                            entry("crop", "Crop outer knots (preview)", true),
                        ];
                        if let Some(axis) = instance().and_then(|instance| missing_axis(session, &instance)) {
                            items.push(entry("axis", format!("Add {axis} knots (exact)"), true));
                        }
                        let grids = instance().map(|instance| grid_levels(session, &instance)).unwrap_or_default();
                        for index in 1..grids.len() {
                            items.push(entry(&format!("edit{index}"), format!("Edit level {index}: {}", grids[index]), true));
                            items.push(entry(&format!("merge{index}"), format!("Merge level {index} (preview)"), true));
                            items.push(entry(&format!("remove{index}"), format!("Remove level {index} (preview)"), true));
                        }
                        items
                    }
                    on_pick=move |value: String| {
                        let Some(id) = layer_id() else { return };
                        let level = |prefix: &str| value.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok()).map(|n| n - 1);
                        match value.as_str() {
                            "refine" => grid_operation(session, id, GridOp::Refine),
                            "coarsen" => grid_operation(session, id, GridOp::Coarsen),
                            "region" => grid_operation(session, id, GridOp::RefineRegion),
                            "extend" => grid_operation(session, id, GridOp::Extend),
                            "crop" => grid_operation(session, id, GridOp::Crop),
                            "axis" => add_axis(session, id),
                            _ => {
                                if let Some(level) = level("edit") {
                                    edit_level(session, id, level);
                                } else if let Some(level) = level("merge") {
                                    grid_operation(session, id, GridOp::MergeLevel(level));
                                } else if let Some(level) = level("remove") {
                                    grid_operation(session, id, GridOp::RemoveLevel(level));
                                }
                            }
                        }
                    }/>
                {move || {
                    let grids = instance().map(|instance| grid_levels(session, &instance)).unwrap_or_default();
                    (grids.len() > 1).then(|| view! {
                        <span class="deformation-levels ribbon-note" title=grids.join("\n")>
                            {format!("editing {}", grids[0])}</span>
                    })
                }}
                {move || instance().and_then(|instance| pending_grid(editor, &instance)).map(|pending| view! {
                    <span class="ribbon-note deformation-pending">{pending.summary()}</span>
                    <button class="plain-button" on:click=move |_| if let Some(id) = layer_id() { resolve_pending_grid(session, id, true) }>"Apply"</button>
                    <button class="plain-button" on:click=move |_| if let Some(id) = layer_id() { resolve_pending_grid(session, id, false) }>"Cancel"</button>
                })}
            </RibbonGroup>
            <RibbonGroup label="History">
                <button class="plain-button" title="Undo (Ctrl+Z)" disabled=move || layer_id().is_none_or(|id| !editor.can_undo(session, id))
                    on:click=move |_| act(undo)>"Undo"</button>
                <button class="plain-button" title="Redo (Ctrl+Shift+Z)" disabled=move || layer_id().is_none_or(|id| !editor.can_redo(session, id))
                    on:click=move |_| act(redo)>"Redo"</button>
                <RibbonMenu label="More" title="Reset, refit and download" disabled=no_field
                    options=move || vec![
                        entry("reset", "Reset to file", true),
                        entry("zero", "Zero all knots", true),
                        entry("refit", "Refit rigid (move the rigid part into the placement)", true),
                        entry("download", "Download field JSON", true),
                        entry("placement", "Download field + placement JSON", true),
                    ]
                    on_pick=move |value: String| match value.as_str() {
                        "reset" => act(reset_to_file),
                        "zero" => act(zero_field),
                        "refit" => act(refit_rigid),
                        "download" => act(download_field),
                        _ => act(download_field_with_placement),
                    }/>
            </RibbonGroup>
            <RibbonGroup label="Display">
                <RibbonMenu label="Display" title="Knot handles, displacement arrows, |D| tint and handle size" disabled=Signal::derive(|| false)
                    options=move || {
                        let tint = editor.tint_um();
                        let size = editor.knot_size();
                        let mut items = vec![
                            entry("knots", check(editor.show_knots(), "Knots"), true),
                            entry("arrows", check(editor.show_arrows(), "Arrows"), true),
                        ];
                        for value in [0.0_f32, 100.0, 250.0, 500.0] {
                            let text = if value == 0.0 { "|D| tint off".to_owned() } else { format!("|D| tint {value:.0} µm") };
                            items.push(entry(&format!("tint{value}"), check(tint == value, &text), true));
                        }
                        for value in [0.5_f64, 1.0, 1.5, 2.0] {
                            items.push(entry(&format!("size{value}"), check(size == value, &format!("Knot size {value}")), true));
                        }
                        items
                    }
                    on_pick=move |value: String| {
                        if value == "knots" {
                            editor.set_show_knots(!editor.show_knots_untracked());
                        } else if value == "arrows" {
                            editor.set_show_arrows(!editor.show_arrows_untracked());
                        } else if let Some(tint) = value.strip_prefix("tint").and_then(|v| v.parse::<f32>().ok()) {
                            editor.set_tint_um(tint);
                        } else if let Some(size) = value.strip_prefix("size").and_then(|v| v.parse::<f64>().ok()) {
                            editor.set_knot_size(size);
                        }
                    }/>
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
