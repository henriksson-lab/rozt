//! Basic source-owned label/object inspection for a placed image; no resampled store.
//! Annotation capability overlay.
use super::placement::effective_placement;
use crate::api::{self as api, OrthogonalPlane as Plane};
use crate::api::{
    FeatureManifest, ImageInstanceOverlays, LayerChannelSummary, ObjectOverlayRequest,
    SelectedLabel3dRequest,
};
use crate::app::http_client::{get_route_abortable, post_route_bytes};
use crate::app::request_authority::RequestAuthority;
use crate::app::services::session::Session;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::sync::Arc;
use wasm_bindgen::prelude::*;
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct InstanceOverlayKey(pub Vec<ImageInstanceOverlays>);
#[derive(Clone, Debug, Eq, PartialEq)]
struct InstanceManifestKey {
    origin: String,
    connection_generation: u64,
    dataset: String,
    instance_id: String,
    source_revision: String,
}
#[derive(Clone)]
pub(in crate::app) struct SourceOverlaySelection {
    pub labels: Vec<String>,
    pub objects: Vec<String>,
    pub opacity: f32,
}
impl Default for SourceOverlaySelection {
    fn default() -> Self {
        Self {
            labels: Vec::new(),
            objects: Vec::new(),
            opacity: 0.5,
        }
    }
}
impl Session {
    pub(in crate::app) fn instance_overlay_requests(self) -> Vec<ImageInstanceOverlays> {
        let states = self.placement_store().overlay_states().get_untracked();
        self.workspace_store()
            .layers
            .get_untracked()
            .into_iter()
            .filter_map(|image| {
                let s = states.get(&image.instance_id)?;
                if !image.visible || (s.labels.is_empty() && s.objects.is_empty()) {
                    return None;
                }
                let color = image
                    .channels
                    .first()
                    .map(|c| c.color_srgb)
                    .unwrap_or([255; 3]);
                let shape = image
                    .storage
                    .as_ref()
                    .map(|s| s.level0_shape_zyx)
                    .unwrap_or([1; 3]);
                let placement = effective_placement(&image);
                Some(ImageInstanceOverlays {
                    instance_id: image.instance_id,
                    source_revision: image.source_revision,
                    placement,
                    labels: s
                        .labels
                        .iter()
                        .map(|name| SelectedLabel3dRequest {
                            name: name.clone(),
                            all: true,
                            selections: Vec::new(),
                            color_domain: None,
                            shaded: true,
                            opacity: s.opacity,
                            surface_only: false,
                            exclude_volume_boundary: false,
                            t: self.workspace_store().timepoint.get_untracked(),
                            segment_map_revision: None,
                        })
                        .collect(),
                    objects: s
                        .objects
                        .iter()
                        .map(|name| ObjectOverlayRequest {
                            name: name.clone(),
                            color,
                            opacity: s.opacity,
                            bounds: [
                                -1.,
                                shape[2] as f64 + 1.,
                                -1.,
                                shape[1] as f64 + 1.,
                                -1.,
                                shape[0] as f64 + 1.,
                            ],
                            toggled_only: false,
                            selected_id: None,
                            gate: None,
                            color_by: None,
                            color_range: None,
                            size_by: None,
                            radius_pixels: Some(4.),
                            t: Some(self.workspace_store().timepoint.get_untracked()),
                            categorical: false,
                            trails: None,
                        })
                        .collect(),
                })
            })
            .collect()
    }
    pub(in crate::app) fn instance_overlay_key(self) -> InstanceOverlayKey {
        InstanceOverlayKey(self.instance_overlay_requests())
    }
    pub(in crate::app) fn refresh_instance_overlays(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let requests = self.instance_overlay_requests();
        if requests.is_empty() {
            self.placement_store()
                .apply(crate::app::PlacementCommand::DisplayMarkersCleared);
            return;
        }
        let key = InstanceOverlayKey(requests.clone());
        if self
            .placement_store()
            .display_markers()
            .get_untracked()
            .is_some_and(|(held, _)| held == key)
        {
            return;
        }
        self.placement_store()
            .apply(crate::app::PlacementCommand::DisplayMarkersCleared);
        let target =
            crate::api::route_target::<newvolim_api_contracts::endpoints::DisplayInstanceOverlays>(
                &self.origin.get_untracked(),
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: identity.route_name.clone(),
                },
                &newvolim_protocol::NoParameters {},
            );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route_bytes(&target, &requests).await,
                Err(error) => Err(error.into()),
            }
            .and_then(|b| newvolim_residency::points::MarkerSet::decode(&b).map_err(Into::into));
            if !self.accepts_workspace_metadata(&identity) || self.instance_overlay_key() != key {
                return;
            }
            match result {
                Ok(markers) => {
                    self.placement_store().apply(
                        crate::app::PlacementCommand::DisplayMarkersLoaded {
                            key,
                            markers: Arc::new(markers),
                        },
                    );
                    self.request_volume();
                }
                Err(e) => self.fail(e.to_string()),
            }
        });
    }
    fn set_instance_overlay(self, instance: &str, name: String, label: bool, enabled: bool) {
        let mut state = self
            .placement_store()
            .overlay_states()
            .get_untracked()
            .get(instance)
            .cloned()
            .unwrap_or_default();
        let list = if label {
            &mut state.labels
        } else {
            &mut state.objects
        };
        list.retain(|v| v != &name);
        if enabled {
            list.push(name);
        }
        self.placement_store()
            .apply(crate::app::PlacementCommand::OverlaySelectionChanged {
                source: instance.to_owned(),
                selection: Some(state),
            });
        self.placement_store()
            .apply(crate::app::PlacementCommand::OverlayRevisionAdvanced);
        self.request_volume();
    }
}
#[component]
pub(in crate::app) fn InstanceOverlaysControl(instance_id: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let instance_id = StoredValue::new(instance_id);
    let open = RwSignal::new(false);
    let manifest = RwSignal::new(None::<(InstanceManifestKey, FeatureManifest)>);
    let authority = RequestAuthority::<InstanceManifestKey>::new();
    on_cleanup(move || authority.retire());
    Effect::new(move |_| {
        if !open.get() {
            return;
        }
        let Some(source) = session
            .workspace_store()
            .layers
            .get()
            .into_iter()
            .find(|layer| layer.instance_id == instance_id.get_value())
        else {
            authority.retire();
            manifest.set(None);
            return;
        };
        let key = InstanceManifestKey {
            origin: session.origin.get(),
            connection_generation: session.connection_generation.get_value(),
            dataset: source.dataset_id.clone(),
            instance_id: source.instance_id.clone(),
            source_revision: source.source_revision.clone(),
        };
        if manifest
            .get_untracked()
            .as_ref()
            .is_some_and(|(held, _)| held == &key)
        {
            return;
        }
        let Ok(ticket) = authority.issue(key.clone()) else {
            return;
        };
        let request_authority = authority;
        let target = api::route_target::<newvolim_api_contracts::endpoints::DatasetFeatures>(
            &key.origin,
            &newvolim_api_contracts::endpoints::DatasetPath {
                dataset: key.dataset.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(m) if request_authority.finish(&ticket) => manifest.set(Some((key, m))),
                Ok(_) => {}
                Err(e) if request_authority.finish(&ticket) => session.fail(e.to_string()),
                Err(_) => {}
            }
        });
    });
    view! { <details on:toggle=move |e:web_sys::Event| {open.set(e.target().and_then(|t|t.dyn_into::<web_sys::Element>().ok()).is_some_and(|e|e.has_attribute("open")));}>
        <summary>"Source labels and objects"</summary>
        <div class="hint">"Categorical mask preview uses a bounded source pyramid. Native labels and object coordinates stay unchanged."</div>
        {move || manifest.get().map(|(_,m)| {
            let mut rows=Vec::new(); for l in m.labels {rows.push((l.name,true));} for o in m.objects {rows.push((o.name,false));}
            if rows.is_empty() {return view!{<div class="hint">"No source labels or objects found."</div>}.into_any();}
            rows.into_iter().map(|(name,label)| {let check=name.clone();let edit=name.clone();view!{
                <label><input type="checkbox" prop:checked=move || session.placement_store().overlay_states().get().get(&instance_id.get_value()).is_some_and(|s|(if label {&s.labels} else {&s.objects}).contains(&check))
                    on:change=move |e|session.set_instance_overlay(&instance_id.get_value(),edit.clone(),label,event_target_checked(&e))/>{format!("{}: {}",if label {"Labels"} else {"Objects"},name)}</label>
            }}).collect_view().into_any()
        })}
    </details> }
}
fn overlay_extent(images: &[LayerChannelSummary], shape: [u32; 3], plane: Plane) -> [f64; 4] {
    let (h, v, _) = plane.axes();
    let mut lo = [0_f64; 2];
    let mut hi = [shape[h] as f64, shape[v] as f64];
    if let Some(reference) = images.iter().find(|i| i.layer_id == 0) {
        for image in images.iter().filter(|i| i.visible) {
            let n = image
                .storage
                .as_ref()
                .map(|s| {
                    [
                        s.level0_shape_zyx[2],
                        s.level0_shape_zyx[1],
                        s.level0_shape_zyx[0],
                    ]
                })
                .unwrap_or(shape.map(u64::from));
            let bounds = image
                .transform
                .voxel_bounds_to_world([-0.5; 3], n.map(|n| n as f64 - 0.5));
            for point in bounds {
                let q = reference.source_transform.world_to_voxel(point);
                for (d, axis) in [h, v].into_iter().enumerate() {
                    lo[d] = lo[d].min(q[axis] + 0.5);
                    hi[d] = hi[d].max(q[axis] + 0.5);
                }
            }
        }
    }
    let size = [hi[0].ceil() - lo[0].floor(), hi[1].ceil() - lo[1].floor()];
    if size.iter().any(|v| !v.is_finite() || *v <= 0. || *v > 1e9) {
        return [0., 0., shape[h] as f64, shape[v] as f64];
    }
    [lo[0].floor(), lo[1].floor(), size[0], size[1]]
}

#[component]
pub(in crate::app) fn InstanceOverlayPlane(
    plane: Plane,
    bounds: Signal<Option<[f64; 4]>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        let markers = session.placement_store().display_markers().get();
        let layers = session.workspace_store().layers.get();
        let cut = session.workspace_store().crosshair.get()[plane.axes().2] as f64;
        let shape = session.workspace_store().voxel_shape.get();
        let Some(canvas) = canvas.get() else {
            return;
        };
        let Some(shape) = shape else {
            return;
        };
        let (h, v, c) = plane.axes();
        let extent = overlay_extent(&layers, shape, plane);
        let factor = (2048. / extent[2].max(extent[3]).max(1.)).min(1.);
        let width = (extent[2] * factor).ceil() as u32;
        let height = (extent[3] * factor).ceil() as u32;
        canvas.set_width(width);
        canvas.set_height(height);
        let Some((key, markers)) = markers else {
            return;
        };
        if key != session.instance_overlay_key() {
            return;
        }
        let Some(reference) = layers.iter().find(|l| l.layer_id == 0) else {
            return;
        };
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height {
            for x in 0..width {
                let mut voxel = [0.; 3];
                voxel[h] = extent[0] + (x as f64 + 0.5) / factor - 0.5;
                voxel[v] = extent[1] + (y as f64 + 0.5) / factor - 0.5;
                voxel[c] = cut;
                let world = reference.source_transform.voxel_to_world(voxel);
                let local =
                    std::array::from_fn(|d| world[d] - reference.source_transform.translation[d]);
                let pixel =
                    &mut rgba[((y * width + x) * 4) as usize..((y * width + x) * 4 + 4) as usize];
                for mask in &markers.masks {
                    let color = mask.sample_scene_rgba(local);
                    let a = color[3] as f32 / 255.;
                    let old = pixel[3] as f32 / 255.;
                    let out = a + old * (1. - a);
                    if out > 0. {
                        for d in 0..3 {
                            pixel[d] = ((pixel[d] as f32 * old * (1. - a) + color[d] as f32 * a)
                                / out)
                                .round() as u8;
                        }
                        pixel[3] = (out * 255.).round() as u8;
                    }
                }
            }
        }
        for point in &markers.points {
            let xyz = [
                point.position_zyx[2] as f64,
                point.position_zyx[1] as f64,
                point.position_zyx[0] as f64,
            ];
            let voxel =
                std::array::from_fn::<_, 3, _>(|d| xyz[d] / reference.source_transform.scale[d]);
            if (voxel[c] - cut).abs() > session.annotation_store().slab.get().max(0.5) {
                continue;
            }
            let u = ((voxel[h] + 0.5 - extent[0]) * factor) as i32;
            let vv = ((voxel[v] + 0.5 - extent[1]) * factor) as i32;
            for dy in -3..=3 {
                for dx in -3..=3 {
                    let (x, y) = (u + dx, vv + dy);
                    if dx * dx + dy * dy <= 9
                        && x >= 0
                        && y >= 0
                        && x < width as i32
                        && y < height as i32
                    {
                        let at = ((y as u32 * width + x as u32) * 4) as usize;
                        rgba[at..at + 4].copy_from_slice(&point.rgba);
                    }
                }
            }
        }
        if let Ok(Some(context)) = canvas.get_context("2d") {
            if let Ok(context) = context.dyn_into::<web_sys::CanvasRenderingContext2d>() {
                if let Ok(data) = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
                    wasm_bindgen::Clamped(&rgba),
                    width,
                    height,
                ) {
                    let _ = context.put_image_data(&data, 0., 0.);
                }
            }
        }
    });
    view! { <canvas class="object-overlay" node_ref=canvas style=move || bounds.get().zip(session.workspace_store().voxel_shape.get()).map(|([l,t,w,h],shape)| {
        let (u,v,_)=plane.axes();let e=overlay_extent(&session.workspace_store().layers.get(),shape,plane);
        let sx=w/shape[u].max(1) as f64;let sy=h/shape[v].max(1) as f64;
        format!("left:{}px;top:{}px;width:{}px;height:{}px;pointer-events:none",l+e[0]*sx,t+e[1]*sy,e[2]*sx,e[3]*sy)
    }).unwrap_or_else(||"display:none".into())></canvas> }
}
