//! Rigid image placement: the Deform ribbon's Placement group, acting on the selected layer.
use crate::app::application::session::Session;
use crate::app::view::ribbon::RibbonGroup;
use leptos::prelude::*;
use newvolim_protocol::{LandmarkPosition, LayerChannelSummary, RigidPlacement};

pub(in crate::app) fn effective_placement(layer: &LayerChannelSummary) -> RigidPlacement {
    layer.canonical_placement()
}

/// Rotate `layer` about one world axis by `angle` degrees, about the image centre or, with
/// `pivot_landmark`, about the selected native 3D landmark.
fn rotate_layer(
    session: Session,
    layer: &LayerChannelSummary,
    axis: usize,
    angle: f64,
    pivot_landmark: bool,
) {
    let pose = effective_placement(layer);
    let shape = layer
        .storage
        .as_ref()
        .map(|s| s.level0_shape_zyx)
        .unwrap_or([1; 3]);
    let center = [
        (shape[2].saturating_sub(1)) as f64 / 2.,
        (shape[1].saturating_sub(1)) as f64 / 2.,
        (shape[0].saturating_sub(1)) as f64 / 2.,
    ];
    let pivot = if pivot_landmark {
        let id = session.resources.annotations().selected.get_untracked();
        let Some(point) = session
            .annotations
            .active()
            .into_iter()
            .find(|a| Some(a.id) == id)
            .and_then(|a| match a.semantic {
                Some(newvolim_protocol::AnnotationSemantic::Landmark(l)) => match l.position {
                    LandmarkPosition::D3 { coordinates } => Some(coordinates),
                    _ => None,
                },
                _ => None,
            })
        else {
            session.fail("Select a native landmark first");
            return;
        };
        let Some(owner) = session.annotation_image() else {
            return;
        };
        owner.transform.voxel_to_world(point)
    } else {
        layer.transform.voxel_to_world(center)
    };
    let half = angle.to_radians() / 2.;
    let mut q = [0., 0., 0., half.cos()];
    q[axis] = half.sin();
    match pose.rotate_about(q, pivot) {
        Ok(next) => session.set_image_placement(layer.layer_id, next, true),
        Err(e) => session.fail(e.to_string()),
    }
}

/// Placement of the selected image layer, as compact ribbon groups: translation (x/y/z, units
/// in the tooltip, applied on change), rotation menu, reset, copy/paste (undo is the ribbon bar's app-wide Undo), and an "Options"
/// disclosure for the rarely changed rotation step and pivot. The reference layer (id 0) is fixed.
#[component]
pub(in crate::app) fn PlacementRibbon(
    #[prop(into)] instance: Signal<Option<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let layer = Memo::new(move |_| {
        let instance = instance.get()?;
        session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .find(|layer| layer.instance_id == instance)
                .cloned()
        })
    });
    let fixed = move || layer.with(|layer| layer.as_ref().is_none_or(|layer| layer.layer_id == 0));
    let unit = move || {
        session.resources.workspace().spatial_units.get()[0]
            .clone()
            .unwrap_or_else(|| "unknown unit".into())
    };
    let pose = move || layer.with(|layer| layer.as_ref().map(effective_placement));
    // Rotation step and pivot are remembered per image, as before.
    let preference = move || {
        layer
            .with_untracked(|layer| layer.as_ref().map(|layer| session.placement_key(&layer.instance_id)))
            .and_then(|key| session.resources.placement().preference(&key).map(|p| (key, p)))
    };
    let degrees = RwSignal::new("5".to_owned());
    let pivot_landmark = RwSignal::new(false);
    Effect::new(move |_| {
        let _ = layer.get();
        let (step, pivot) = preference()
            .map(|(_, preference)| preference)
            .unwrap_or(("5".into(), false));
        degrees.set(step);
        pivot_landmark.set(pivot);
    });
    let remember_preference = move || {
        if let Some(key) =
            layer.with_untracked(|layer| layer.as_ref().map(|layer| session.placement_key(&layer.instance_id)))
        {
            session.resources.placement().apply(
                crate::app::services::placement_store::PlacementCommand::PreferenceChanged {
                    key,
                    degrees: degrees.get_untracked(),
                    pivot_landmark: pivot_landmark.get_untracked(),
                },
            );
        }
    };
    let clipboard = StoredValue::new(None::<RigidPlacement>);
    let copied = RwSignal::new(false);
    let set_axis = move |axis: usize, text: String| {
        let Some(layer) = layer.get_untracked() else {
            return;
        };
        let pose = effective_placement(&layer);
        let Ok(value) = text.trim().parse::<f64>() else {
            session.fail("Offset must be a finite number");
            return;
        };
        let mut translation = pose.translation_xyz;
        translation[axis] = value;
        match RigidPlacement::new(pose.rotation_xyzw, translation) {
            Ok(next) if next != pose => session.set_image_placement(layer.layer_id, next, true),
            Ok(_) => {}
            Err(e) => session.fail(e.to_string()),
        }
    };
    let rotate = move |axis: usize, sign: f64| {
        let Some(layer) = layer.get_untracked() else {
            return;
        };
        match degrees.get_untracked().trim().parse::<f64>() {
            Ok(step) if step.is_finite() => {
                rotate_layer(session, &layer, axis, sign * step, pivot_landmark.get_untracked())
            }
            _ => session.fail("Rotation step must be finite"),
        }
    };
    let pose_tool = use_context::<crate::app::features::layer_pose::PoseTool>();
    let euler = move || pose().map(crate::app::features::layer_pose::quaternion_to_euler_zyx);
    let set_rotation_axis = move |axis: usize, text: String| {
        let Some(layer) = layer.get_untracked() else {
            return;
        };
        let Ok(value) = text.trim().parse::<f64>() else {
            session.fail("Rotation must be a finite number of degrees");
            return;
        };
        let mut angles = crate::app::features::layer_pose::quaternion_to_euler_zyx(effective_placement(&layer));
        angles[axis] = value;
        crate::app::features::layer_pose::set_euler(session, &layer, angles);
    };
    let pivot_value = move |axis: usize| {
        pose_tool
            .zip(layer.with(|layer| layer.as_ref().map(|layer| layer.instance_id.clone())))
            .and_then(|(tool, instance)| tool.pivot_of(&instance))
            .map(|pivot| format!("{:.2}", pivot[axis]))
            .unwrap_or_default()
    };
    let set_pivot_axis = move |axis: usize, text: String| {
        let Some(tool) = pose_tool else { return };
        let Some(instance) = layer.with_untracked(|layer| layer.as_ref().map(|layer| layer.instance_id.clone())) else {
            return;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            tool.set_pivot_of(&instance, None);
            return;
        }
        let Ok(value) = text.parse::<f64>() else {
            session.fail("Pivot must be a finite number");
            return;
        };
        let mut pivot = tool.pivot_of_untracked(&instance).unwrap_or_else(|| {
            layer
                .get_untracked()
                .map(|layer| crate::app::features::layer_pose::layer_centre(&layer))
                .unwrap_or([0.; 3])
        });
        pivot[axis] = value;
        tool.set_pivot_of(&instance, Some(pivot));
    };
    let armed = move || {
        pose_tool.is_some_and(|tool| {
            layer.with(|layer| layer.as_ref().is_some_and(|layer| tool.is_member(&layer.instance_id)))
        })
    };
    let armed_count = move || pose_tool.map_or(0, |tool| tool.members().len());
    let copy_pose = move |_| {
        let Some(layer) = layer.get_untracked() else { return };
        let text = crate::app::features::layer_pose::export_pose_json(session, &layer);
        leptos::task::spawn_local(async move {
            use crate::app::services::browser_clipboard::{write_browser_clipboard, write_legacy_browser_clipboard};
            let result = match write_browser_clipboard(&text).await {
                Ok(()) => Ok(()),
                Err(_) => write_legacy_browser_clipboard(&text),
            };
            match result {
                Ok(()) => session.set_ui_status("Pose JSON copied"),
                Err(message) => session.fail(format!("Could not copy the pose: {message}")),
            }
        });
    };
    let download_pose = move |_| {
        let Some(layer) = layer.get_untracked() else { return };
        let text = crate::app::features::layer_pose::export_pose_json(session, &layer);
        let name = format!("pose_{}.json", layer.instance_id);
        if let Err(message) = crate::app::features::layer_pose::download_text(&name, &text) {
            session.fail(message);
        }
    };
    view! {
        <RibbonGroup label="Transform">
            <div class="placement-axes" title="Rotation of the selected image, R = Rz(z)·Ry(y)·Rx(x) in degrees; entering a value keeps the pivot (or the image centre) fixed">
                {["rx", "ry", "rz"].into_iter().enumerate().map(|(axis, name)| view! {
                    <label class="ribbon-number">{name}
                        <input type="number" step="any" aria-label=format!("Rotation {name} (degrees)")
                            disabled=fixed
                            prop:value=move || euler().map(|e| format!("{:.3}", e[axis])).unwrap_or_default()
                            on:change=move |ev| set_rotation_axis(axis, event_target_value(&ev))/></label>
                }).collect_view()}
            </div>
            <div class="placement-axes" title=move || format!("Pivot for rotations, dataset physical ({}); empty = image centre. Paste a copied position into the last box to set it", unit())>
                {["px", "py", "pz"].into_iter().enumerate().map(|(axis, name)| view! {
                    <label class="ribbon-number">{name}
                        <input type="text" inputmode="decimal" aria-label=format!("Pivot {name}") placeholder="centre" style="width:5.5em"
                            prop:value=move || pivot_value(axis)
                            on:change=move |ev| set_pivot_axis(axis, event_target_value(&ev))/></label>
                }).collect_view()}
                <input type="text" class="pose-point-paste" aria-label="Pivot from point" placeholder="paste point JSON" style="width:9em"
                    title="Pivot from point: paste a copied position (pane menu: Copy position) here"
                    on:change=move |ev| {
                        let text = event_target_value(&ev);
                        let input = event_target::<web_sys::HtmlInputElement>(&ev);
                        input.set_value("");
                        if text.trim().is_empty() { return; }
                        match crate::app::features::layer_pose::parse_point(session, &text) {
                            Ok(point) => if let (Some(tool), Some(instance)) = (pose_tool, layer.with_untracked(|layer| layer.as_ref().map(|layer| layer.instance_id.clone()))) {
                                tool.set_pivot_of(&instance, Some(point));
                                session.set_ui_status("Pivot set from point");
                            },
                            Err(message) => session.fail(message),
                        }
                    }/>
            </div>
            <div class="placement-actions">
                {move || pose_tool.map(|tool| if armed() {
                    view! { <span class="pose-armed-chip" title="Gizmo in the 2D panes: drag the centre to move, the ring to rotate, the square to move the pivot (Shift = finer); arrows move 1 voxel (Shift 10), comma and period rotate 0.5° (Shift 2°); Esc ends">{move || if armed_count() > 1 { format!("armed: {} layers", armed_count()) } else { "armed".to_owned() }}
                        <button class="plain-button" aria-label="Stop transforming" on:click=move |_| tool.arm(session, None)>"✕"</button></span> }.into_any()
                } else {
                    view! { <button class="plain-button" disabled=fixed
                        title="Transform this image with a move/rotate gizmo in the 2D panes"
                        on:click=move |_| if let Some(layer) = layer.get_untracked() { tool.arm(session, Some(layer.instance_id)); }>"Arm"</button> }.into_any()
                })}
                <button class="plain-button" title="Copy this image's pose as JSON (layer, rotation, translation, 4×4 matrices, pivot; dataset physical units)"
                    disabled=move || layer.with(Option::is_none) on:click=copy_pose>"Copy pose"</button>
                <button class="plain-button" title="Download this image's pose JSON"
                    disabled=move || layer.with(Option::is_none) on:click=download_pose>"Save pose"</button>
            </div>
        </RibbonGroup>
        <RibbonGroup label="Placement">
            <div class="placement-axes" title=move || format!("Translation of the selected image ({}); press Enter or leave the field to apply", unit())>
                {["x", "y", "z"].into_iter().enumerate().map(|(axis, name)| view! {
                    <label class="ribbon-number">{name}
                        <input type="number" step="any" aria-label=format!("Translation {name}")
                            disabled=fixed
                            prop:value=move || pose().map(|p| format!("{}", p.translation_xyz[axis])).unwrap_or_default()
                            on:change=move |ev| set_axis(axis, event_target_value(&ev))/></label>
                }).collect_view()}
            </div>
            <select class="ribbon-menu" aria-label="Rotate" title="Rotate the whole image by the rotation step (Options) about its centre or the selected landmark"
                disabled=fixed
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    let select = event_target::<web_sys::HtmlSelectElement>(&ev);
                    select.set_value("");
                    let _ = select.blur();
                    match value.as_str() {
                        "+x" => rotate(0, 1.), "-x" => rotate(0, -1.),
                        "+y" => rotate(1, 1.), "-y" => rotate(1, -1.),
                        "+z" => rotate(2, 1.), "-z" => rotate(2, -1.),
                        "flipx" => if let Some(layer) = layer.get_untracked() { rotate_layer(session, &layer, 0, 180., pivot_landmark.get_untracked()) },
                        "flipy" => if let Some(layer) = layer.get_untracked() { rotate_layer(session, &layer, 1, 180., pivot_landmark.get_untracked()) },
                        _ => {}
                    }
                }>
                <option value="" selected>"Rotate ▾"</option>
                <option value="+x">{move || format!("rx +{}°", degrees.get())}</option>
                <option value="-x">{move || format!("rx −{}°", degrees.get())}</option>
                <option value="+y">{move || format!("ry +{}°", degrees.get())}</option>
                <option value="-y">{move || format!("ry −{}°", degrees.get())}</option>
                <option value="+z">{move || format!("rz +{}°", degrees.get())}</option>
                <option value="-z">{move || format!("rz −{}°", degrees.get())}</option>
                <option value="flipx">"Turn over x (180°)"</option>
                <option value="flipy">"Turn over y (180°)"</option>
            </select>
            <div class="placement-actions">
                <button class="plain-button" title="Identity placement (authored scale and origin are kept)" disabled=fixed
                    on:click=move |_| if let Some(layer) = layer.get_untracked() {
                        session.set_image_placement(layer.layer_id, RigidPlacement::IDENTITY, true)
                    }>"Reset"</button>
                <button class="plain-button" title="Copy this image's placement (paste it onto another image)"
                    disabled=move || layer.with(Option::is_none)
                    on:click=move |_| {
                        let Some(pose) = pose() else { return };
                        clipboard.set_value(Some(pose));
                        copied.set(true);
                    }>"Copy"</button>
                <button class="plain-button" title="Apply the copied placement to this image"
                    disabled=move || fixed() || !copied.get()
                    on:click=move |_| {
                        if let (Some(layer), Some(pose)) = (layer.get_untracked(), clipboard.get_value()) {
                            session.set_image_placement(layer.layer_id, pose, true);
                        }
                    }>"Paste"</button>
            </div>
            <details class="card-menu placement-options">
                <summary title="Rotation step and pivot">"⚙"</summary>
                <div class="card-menu-popover placement-options-popover">
                    <label class="ribbon-number" title="Degrees per rotate step">"Step (°)"
                        <input type="number" step="any" prop:value=move || degrees.get()
                            on:change=move |ev| { degrees.set(event_target_value(&ev)); remember_preference(); }/></label>
                    <label class="ribbon-check">
                        <input type="checkbox" prop:checked=move || pivot_landmark.get()
                            on:change=move |ev| { pivot_landmark.set(event_target_checked(&ev)); remember_preference(); }/>
                        "Pivot at selected landmark (otherwise image centre)"</label>
                </div>
            </details>
            {move || fixed().then(|| view! { <span class="ribbon-note">{move || if layer.with(Option::is_none) { "no image selected" } else { "reference (fixed)" }}</span> })}
        </RibbonGroup>
    }
}
