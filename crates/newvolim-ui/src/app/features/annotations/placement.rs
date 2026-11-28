//! The Deform ribbon's Selection and Transform groups: what is selected, quick rotations, reset,
//! and a collapsible Position panel with the numbers (rotation in degrees, offset in µm or mm).
//! The move/rotate gizmo in the panes is the main tool; numbers are hidden until asked for.
use crate::app::application::session::Session;
use crate::app::features::layer_pose::{self, PoseTool};
use crate::app::features::selection::Selection;
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;
use newvolim_protocol::{LayerChannelSummary, RigidPlacement};

pub(in crate::app) fn effective_placement(layer: &LayerChannelSummary) -> RigidPlacement {
    layer.canonical_placement()
}

/// Display unit for offsets of `layer`: millimetres for images of 5 mm or more (when the data
/// are in micrometres), otherwise the dataset unit. Returns (label, factor from dataset units).
fn offset_unit(session: Session, layer: &LayerChannelSummary) -> (String, f64) {
    let unit = session.resources.workspace().spatial_units.get_untracked()[0].clone().unwrap_or_default();
    let micrometre = matches!(unit.as_str(), "micrometer" | "micrometre" | "um" | "µm");
    let shape = layer.storage.as_ref().map(|s| s.level0_shape_zyx).unwrap_or([1; 3]);
    let extent = (0..3).map(|d| shape[2 - d] as f64 * layer.transform.scale[d].abs()).fold(0.0_f64, f64::max);
    match (micrometre, extent >= 5000.0) {
        (true, true) => ("mm".into(), 1e-3),
        (true, false) => ("µm".into(), 1.0),
        (false, _) if unit.is_empty() => ("units".into(), 1.0),
        (false, _) => (unit, 1.0),
    }
}

/// Selection summary, quick transforms and the Position panel.
#[component]
pub(in crate::app) fn PlacementRibbon() -> impl IntoView {
    let session = expect_context::<Session>();
    let (Some(selection), Some(tool)) = (use_context::<Selection>(), use_context::<PoseTool>()) else {
        return ().into_any();
    };
    let members = Memo::new(move |_| tool.members());
    let count = move || members.with(Vec::len);
    // The one layer the Position panel edits.
    let single = Memo::new(move |_| {
        let members = members.get();
        let [instance] = members.as_slice() else { return None };
        session.resources.workspace().layers.with(|layers| {
            layers.iter().find(|layer| layer.instance_id == *instance).cloned()
        })
    });
    let reference_only = move || {
        count() == 0 && !tool.selection().with(Vec::is_empty)
    };
    let readonly = move || session.readonly();
    let summary = move || crate::app::features::selection::summary(session, selection);
    let clipboard = StoredValue::new(None::<RigidPlacement>);
    let copied = RwSignal::new(false);
    let euler = move || single.with(|layer| layer.as_ref().map(|layer| layer_pose::quaternion_to_euler_zyx(effective_placement(layer))));
    let unit = move || single.with(|layer| layer.as_ref().map(|layer| offset_unit(session, layer)));
    let set_rotation_axis = move |axis: usize, text: String| {
        let Some(layer) = single.get_untracked() else { return };
        let Ok(value) = text.trim().parse::<f64>() else {
            session.fail("Rotation must be a number of degrees");
            return;
        };
        let mut angles = layer_pose::quaternion_to_euler_zyx(effective_placement(&layer));
        angles[axis] = value;
        layer_pose::set_euler(session, tool, &layer, angles);
    };
    let set_offset_axis = move |axis: usize, text: String| {
        let Some(layer) = single.get_untracked() else { return };
        let Ok(value) = text.trim().parse::<f64>() else {
            session.fail("Offset must be a number");
            return;
        };
        let factor = offset_unit(session, &layer).1;
        let pose = effective_placement(&layer);
        let mut translation = pose.translation_xyz;
        translation[axis] = value / factor;
        match RigidPlacement::new(pose.rotation_xyzw, translation) {
            Ok(next) if next != pose => session.set_image_placement(layer.layer_id, next, true),
            Ok(_) => {}
            Err(e) => session.fail(e.to_string()),
        }
    };
    view! {
        <RibbonGroup label="Selection">
            <span class="ribbon-note selection-summary"
                title="Click an image or annotation in a 2D pane or the 3D view to select it. Shift-click (or Ctrl-click) adds or removes. Esc or a click on empty space selects nothing. The layer list selects too.">
                {move || summary().unwrap_or_else(|| "Nothing selected".to_owned())}</span>
            {move || summary().is_some().then(|| view! {
                <button class="plain-button" title="Select nothing (Esc)" aria-label="Clear selection"
                    on:click=move |_| selection.clear()>"Clear"</button>
            })}
        </RibbonGroup>
        <RibbonGroup label="Transform">
            <select class="ribbon-menu" aria-label="Rotate" disabled=move || count() == 0 || readonly()
                title="Rotate the selected image(s) in the active 2D pane, about the rotation centre. Free rotation: drag the ring of the gizmo."
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    let select = event_target::<web_sys::HtmlSelectElement>(&ev);
                    select.set_value("");
                    let _ = select.blur();
                    match value.as_str() {
                        "flip-h" => layer_pose::rotate_selection(session, tool, 0.0, Some(true)),
                        "flip-v" => layer_pose::rotate_selection(session, tool, 0.0, Some(false)),
                        other => if let Ok(degrees) = other.parse::<f64>() {
                            layer_pose::rotate_selection(session, tool, degrees, None);
                        },
                    }
                }>
                <option value="" selected>"Rotate ▾"</option>
                <option value="90">"90° clockwise"</option>
                <option value="-90">"90° counter-clockwise"</option>
                <option value="180">"180°"</option>
                <option value="15">"15° clockwise"</option>
                <option value="-15">"15° counter-clockwise"</option>
                <option value="flip-h">"Turn over (top ↔ bottom)"</option>
                <option value="flip-v">"Turn over (left ↔ right)"</option>
            </select>
            <button class="plain-button" title="Put the selected image(s) back where they were loaded (Ctrl+Z undoes)"
                disabled=move || count() == 0 || readonly() || !layer_pose::selection_is_moved(session, tool)
                on:click=move |_| layer_pose::reset_selection(session, tool)>"Reset position"</button>
            <details class="card-menu position-panel">
                <summary title="Show the exact position of the selected image: rotation and offset, editable">"Position ▾"</summary>
                <div class="card-menu-popover position-popover">
                    {move || match single.get() {
                        None => view! {
                            <p class="hint">{move || if reference_only() {
                                "The reference image is fixed; select another image.".to_owned()
                            } else if count() > 1 {
                                format!("{} images selected: select one to see or type its position.", count())
                            } else {
                                "Select an image to see its position.".to_owned()
                            }}</p>
                        }.into_any(),
                        Some(_) => view! {
                            <div class="position-grid">
                                <span class="position-heading" title="Rotation about the rotation centre, R = Rz·Ry·Rx">"Rotation (°)"</span>
                                {["x", "y", "z"].into_iter().enumerate().map(|(axis, name)| view! {
                                    <label class="ribbon-number">{name}
                                        <input type="number" step="any" aria-label=format!("Rotation about {name} (degrees)")
                                            disabled=readonly
                                            prop:value=move || euler().map(|e| format!("{:.2}", e[axis])).unwrap_or_default()
                                            on:change=move |ev| set_rotation_axis(axis, event_target_value(&ev))/></label>
                                }).collect_view()}
                                <span class="position-heading" title="How far the image is moved from where it was loaded">
                                    {move || format!("Offset ({})", unit().map(|u| u.0).unwrap_or_default())}</span>
                                {["x", "y", "z"].into_iter().enumerate().map(|(axis, name)| view! {
                                    <label class="ribbon-number">{name}
                                        <input type="number" step="any" aria-label=format!("Offset {name}")
                                            disabled=readonly
                                            prop:value=move || single.with(|layer| layer.as_ref().map(|layer| {
                                                let (_, factor) = offset_unit(session, layer);
                                                let value = effective_placement(layer).translation_xyz[axis] * factor;
                                                if factor < 1.0 { format!("{value:.3}") } else { format!("{value:.1}") }
                                            })).unwrap_or_default()
                                            on:change=move |ev| set_offset_axis(axis, event_target_value(&ev))/></label>
                                }).collect_view()}
                            </div>
                        }.into_any(),
                    }}
                    <div class="position-actions">
                        <span class="hint" title="Drag the gizmo's small square to move the rotation centre">
                            {move || if tool.has_custom_pivot() { "Rotation centre: custom" } else { "Rotation centre: image centre" }}</span>
                        {move || tool.has_custom_pivot().then(|| view! {
                            <button class="plain-button" title="Rotate about the image centre again"
                                on:click=move |_| { tool.set_armed_pivot(None); }>"Use image centre"</button>
                        })}
                    </div>
                    <div class="position-actions">
                        <button class="plain-button" title="Remember this image's position, to give another image the same one"
                            disabled=move || single.with(Option::is_none)
                            on:click=move |_| {
                                if let Some(layer) = single.get_untracked() {
                                    clipboard.set_value(Some(effective_placement(&layer)));
                                    copied.set(true);
                                }
                            }>"Copy position"</button>
                        <button class="plain-button" title="Give the selected image the copied position"
                            disabled=move || single.with(Option::is_none) || !copied.get() || readonly()
                            on:click=move |_| {
                                if let (Some(layer), Some(pose)) = (single.get_untracked(), clipboard.get_value()) {
                                    session.set_image_placement(layer.layer_id, pose, true);
                                }
                            }>"Paste position"</button>
                    </div>
                </div>
            </details>
        </RibbonGroup>
    }
    .into_any()
}
