//! Rigid annotation/landmark scene placement.
use crate::app::application::session::Session;
use crate::scene_requests::SceneMutation;
use leptos::prelude::*;
use newvolim_protocol::{
    ImageInstancePlacementEdit, LandmarkPosition, LayerChannelSummary, RigidPlacement,
};
use wasm_bindgen::prelude::*;

pub(in crate::app) fn effective_placement(layer: &LayerChannelSummary) -> RigidPlacement {
    layer.canonical_placement()
}

#[component]
pub(in crate::app) fn PlacementControls(layer: LayerChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let layer_id = layer.layer_id;
    let pose = effective_placement(&layer);
    let offset = RwSignal::new(pose.translation_xyz.map(|x| x.to_string()));
    let preference_key = StoredValue::new(session.placement_key(&layer.instance_id));
    let preferences = session
        .resources
        .placement()
        .preference(&preference_key.get_value())
        .unwrap_or(("5".into(), false));
    let degrees = RwSignal::new(preferences.0);
    let pivot_landmark = RwSignal::new(preferences.1);
    let unit = session.resources.workspace().spatial_units.get_untracked()[0]
        .clone()
        .unwrap_or_else(|| "unknown unit".into());
    let fixed = layer_id == 0;
    let open_key = StoredValue::new(session.placement_key(&layer.instance_id));
    let source = StoredValue::new(layer);
    let rotate = move |axis: usize, angle: f64| {
        let layer = source.get_value();
        let pose = effective_placement(&layer);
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
        let pivot = if pivot_landmark.get_untracked() {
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
            Ok(next) => session.set_image_placement(layer_id, next, true),
            Err(e) => session.fail(e.to_string()),
        }
    };
    view! {
        <details class="image-placement" open=move || session.resources.placement().open().get().contains(&open_key.get_value())
            on:toggle=move |event: web_sys::Event| {
                let open = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|e| e.has_attribute("open"));
                session.resources.placement().apply(crate::app::services::placement_store::PlacementCommand::DisclosureChanged { key: open_key.get_value(), open });
            }>
            <summary>"Placement"</summary>
            <div class="hint">{if fixed { "Reference image (fixed)" } else { "Proper rigid placement · Z/contact not fitted" }}</div>
            <div class="hint">{format!("Physical offsets ({unit}); authored scale and origin retained")}</div>
            <fieldset disabled=fixed>
                <div class="image-translation-grid">
                    {["X", "Y", "Z"].into_iter().enumerate().map(|(axis, name)| view! {
                        <label>{name}<input type="number" step="any" prop:value=move || offset.get()[axis].clone()
                            on:input=move |e| offset.update(|v| v[axis] = event_target_value(&e))/></label>
                    }).collect_view()}
                </div>
                <div class="row">
                    <button class="plain-button" on:click=move |_| {
                        match offset.get_untracked().map(|s| s.parse::<f64>()) {
                            [Ok(x), Ok(y), Ok(z)] => match RigidPlacement::new(pose.rotation_xyzw, [x,y,z]) {
                                Ok(next) => session.set_image_placement(layer_id, next, true), Err(e) => session.fail(e.to_string()),
                            },
                            _ => session.fail("Offsets must be three finite numbers"),
                        }
                    }>"Apply offsets"</button>
                    <button class="plain-button" on:click=move |_| {
                        let key = session.placement_key(&source.get_value().instance_id);
                        if let Some(previous) = session.resources.placement().pop_undo(&key) { session.set_image_placement(layer_id, previous, false); }
                    }>"Undo"</button>
                    <button class="plain-button" on:click=move |_| session.set_image_placement(layer_id, RigidPlacement::IDENTITY, true)>"Reset"</button>
                </div>
                <label>"Rotation step (degrees)"<input type="number" step="any" prop:value=move || degrees.get() on:input=move |e| {let value=event_target_value(&e);degrees.set(value.clone());session.resources.placement().apply(crate::app::services::placement_store::PlacementCommand::PreferenceChanged { key: preference_key.get_value(), degrees: value, pivot_landmark: pivot_landmark.get_untracked() });}/></label>
                <label><input type="checkbox" prop:checked=move || pivot_landmark.get() on:change=move |e| {let value=event_target_checked(&e);pivot_landmark.set(value);session.resources.placement().apply(crate::app::services::placement_store::PlacementCommand::PreferenceChanged { key: preference_key.get_value(), degrees: degrees.get_untracked(), pivot_landmark: value });}/>
                    " Pivot at selected landmark (otherwise image centre)"</label>
                <div class="row">
                    {["X", "Y", "Z"].into_iter().enumerate().flat_map(|(axis, name)| [-1., 1.].into_iter().map(move |sign| view! {
                        <button class="plain-button" on:click=move |_| { match degrees.get_untracked().parse::<f64>() {
                            Ok(value) if value.is_finite() => rotate(axis, sign * value), _ => session.fail("Rotation step must be finite"),
                        }} >{format!("{}{}", if sign < 0. { "−" } else { "+" }, name)}</button>
                    })).collect_view()}
                </div>
                <div class="row"><button class="plain-button" on:click=move |_| rotate(0, 180.)>"Turn over X"</button><button class="plain-button" on:click=move |_| rotate(1, 180.)>"Turn over Y"</button></div>
            </fieldset>
        </details>
    }
}
