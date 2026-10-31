//! Rigid scene placement only. Native voxel coordinates and authored calibration stay fixed.
use super::http_client::put_route;
use super::{api, js_error, spawn_local, Session};
use crate::api::{
    route_target, ImageInstancePlacementEdit, LandmarkPosition, LayerChannelSummary, RigidPlacement,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

pub(super) fn effective_placement(layer: &LayerChannelSummary) -> RigidPlacement {
    layer.canonical_placement()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Candidate {
    schema_version: u32,
    reference_dataset_id: String,
    reference_revision: String,
    moving_dataset_id: String,
    moving_revision: String,
    physical_unit: String,
    placement: RigidPlacement,
    z_status: String,
}

impl Session {
    fn placement_key(self, instance: &str) -> String {
        format!(
            "{}:{instance}",
            self.dataset.get_untracked().unwrap_or_default()
        )
    }
    pub(super) fn set_image_placement(self, layer_id: u64, pose: RigidPlacement, remember: bool) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let primary = identity.route_name.clone();
        let Some(layer) = self
            .workspace_store()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == layer_id)
        else {
            return;
        };
        if layer_id == 0 {
            self.fail("The reference image is fixed");
            return;
        }
        let key = self.placement_key(&layer.instance_id);
        let previous = effective_placement(&layer);
        let origin = self.origin.get_untracked();
        let edit = ImageInstancePlacementEdit {
            placement: pose,
            source_revision: layer.source_revision.clone(),
            physical_unit: self.workspace_store().spatial_units.get_untracked()[0]
                .clone()
                .unwrap_or_default(),
        };
        spawn_local(async move {
            let result = async {
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacyDisplayLayerPlacement,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetLayerPath {
                        dataset: primary.clone(),
                        layer: layer_id,
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                put_route(&target, &edit).await
            }
            .await;
            match result {
                Ok(layers) if self.accepts_workspace_metadata(&identity) => {
                    if remember && previous != pose {
                        self.placement_store()
                            .apply(super::PlacementCommand::RememberPlacement {
                                key,
                                placement: previous,
                            });
                    }
                    self.image_layers_changed(layers, "Image placement applied; source unchanged");
                }
                Ok(_) => {}
                Err(message) => self.fail(message.to_string()),
            }
        });
    }
    fn import_placement(self, layer_id: u64, text: &str) -> Result<(), String> {
        let candidate: Candidate =
            serde_json::from_str(text).map_err(|e| format!("Candidate: {e}"))?;
        let layers = self.workspace_store().layers.get_untracked();
        let moving = layers
            .iter()
            .find(|l| l.layer_id == layer_id)
            .ok_or("Moving image is missing")?;
        let reference = layers
            .iter()
            .find(|l| l.layer_id == 0)
            .ok_or("Reference image is missing")?;
        if candidate.schema_version != 1
            || candidate.reference_dataset_id != reference.dataset_id
            || candidate.reference_revision != reference.source_revision
            || candidate.moving_dataset_id != moving.dataset_id
            || candidate.moving_revision != moving.source_revision
        {
            return Err("Candidate sources/revisions do not match these images".into());
        }
        let unit = self.workspace_store().spatial_units.get_untracked()[0]
            .clone()
            .unwrap_or_default();
        if candidate.physical_unit != unit {
            return Err(format!("Candidate unit must be {unit}"));
        }
        if candidate.z_status != "unverified" && candidate.z_status != "verified" {
            return Err("Candidate must explicitly declare zStatus: unverified or verified".into());
        }
        self.set_image_placement(layer_id, candidate.placement, true);
        Ok(())
    }
}

#[component]
pub(super) fn PlacementControls(layer: LayerChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let layer_id = layer.layer_id;
    let pose = effective_placement(&layer);
    let offset = RwSignal::new(pose.translation_xyz.map(|x| x.to_string()));
    let preference_key = StoredValue::new(session.placement_key(&layer.instance_id));
    let preferences = session
        .placement_store()
        .preference(&preference_key.get_value())
        .unwrap_or(("5".into(), false));
    let degrees = RwSignal::new(preferences.0);
    let pivot_landmark = RwSignal::new(preferences.1);
    let unit = session.workspace_store().spatial_units.get_untracked()[0]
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
            let id = session.annotation_store().selected.get_untracked();
            let Some(point) = session
                .active_annotations()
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
        <details class="image-placement" open=move || session.placement_store().open().get().contains(&open_key.get_value())
            on:toggle=move |event: web_sys::Event| {
                let open = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|e| e.has_attribute("open"));
                session.placement_store().apply(super::PlacementCommand::DisclosureChanged { key: open_key.get_value(), open });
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
                        if let Some(previous) = session.placement_store().pop_undo(&key) { session.set_image_placement(layer_id, previous, false); }
                    }>"Undo"</button>
                    <button class="plain-button" on:click=move |_| session.set_image_placement(layer_id, RigidPlacement::IDENTITY, true)>"Reset"</button>
                </div>
                <label>"Rotation step (degrees)"<input type="number" step="any" prop:value=move || degrees.get() on:input=move |e| {let value=event_target_value(&e);degrees.set(value.clone());session.placement_store().apply(super::PlacementCommand::PreferenceChanged { key: preference_key.get_value(), degrees: value, pivot_landmark: pivot_landmark.get_untracked() });}/></label>
                <label><input type="checkbox" prop:checked=move || pivot_landmark.get() on:change=move |e| {let value=event_target_checked(&e);pivot_landmark.set(value);session.placement_store().apply(super::PlacementCommand::PreferenceChanged { key: preference_key.get_value(), degrees: degrees.get_untracked(), pivot_landmark: value });}/>
                    " Pivot at selected landmark (otherwise image centre)"</label>
                <div class="row">
                    {["X", "Y", "Z"].into_iter().enumerate().flat_map(|(axis, name)| [-1., 1.].into_iter().map(move |sign| view! {
                        <button class="plain-button" on:click=move |_| { match degrees.get_untracked().parse::<f64>() {
                            Ok(value) if value.is_finite() => rotate(axis, sign * value), _ => session.fail("Rotation step must be finite"),
                        }} >{format!("{}{}", if sign < 0. { "−" } else { "+" }, name)}</button>
                    })).collect_view()}
                </div>
                <div class="row"><button class="plain-button" on:click=move |_| rotate(0, 180.)>"Turn over X"</button><button class="plain-button" on:click=move |_| rotate(1, 180.)>"Turn over Y"</button></div>
                <label>"Import candidate pose"<input type="file" accept="application/json,.json" on:change=move |event| {
                    let file = event.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()).and_then(|i| i.files()).and_then(|f| f.get(0));
                    if let Some(file) = file { spawn_local(async move {
                        match wasm_bindgen_futures::JsFuture::from(file.text()).await {
                            Ok(text) => if let Err(e) = session.import_placement(layer_id, &text.as_string().unwrap_or_default()) { session.fail(e.to_string()); },
                            Err(e) => session.fail(js_error(e)),
                        }
                    }); }
                }/></label>
                <div class="hint">"Candidate requires matching dataset IDs, source revisions and physical unit. Save/share the comparison using the existing view controls."</div>
            </fieldset>
        </details>
    }
}
