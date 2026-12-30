use crate::app::application::session::Session;
use crate::app::services::http_client::post_route;
use crate::transport::core::route_target;
use leptos::{prelude::*, task::spawn_local};
use newvolim_api_contracts::endpoints::{
    DatasetPath, DatasetSpectrum, SpectrumQuery, SpectrumResponse,
};
use newvolim_protocol::{LayerChannelSummary, NoParameters, OrthogonalPlane};
use newvolim_scene::authoring::{Annotation, Geometry};
use std::fmt::Write;

#[component]
pub(super) fn SpectrumPanel(pane: u8) -> impl IntoView {
    let session = expect_context::<Session>();
    let result = RwSignal::new(None::<Result<SpectrumResponse, String>>);
    let status = RwSignal::new(String::new());
    let mobility = RwSignal::new(false);
    let source_layer = RwSignal::new(0u64);
    let request_id = StoredValue::new(0u64);
    let workspace = session.resources.workspace();
    Effect::new(move |_| {
        workspace.identity.track();
        request_id.update_value(|value| *value = value.wrapping_add(1));
        result.set(None);
        source_layer.set(0);
        status.set(String::new());
    });
    let selected_region = move || {
        let target = session.editor_target(false);
        let annotation = session
            .editor_layers(false)
            .into_iter()
            .find(|layer| Some(layer.id) == target.layer)?
            .annotations
            .into_iter()
            .find(|item| {
                Some(item.id) == target.selected
                    && item.orthogonal_plane == OrthogonalPlane::Xy
                    && matches!(
                        item.geometry,
                        Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                    )
            })?;
        Some((target.instance, annotation))
    };
    let sample = move |use_region: bool| {
        let Some(context) = session.workspace_requests.context() else {
            return;
        };
        let layers = workspace.layers.get_untracked();
        let Some(reference) = layers.iter().find(|layer| layer.layer_id == 0) else {
            return;
        };
        let Some(source) = layers
            .iter()
            .find(|layer| layer.layer_id == source_layer.get_untracked())
        else {
            status.set("Select a spectral image".into());
            return;
        };
        let dataset = if source.layer_id == 0 {
            context.dataset().to_owned()
        } else {
            source.dataset_id.clone()
        };
        let (pixel, geometry) = if use_region {
            let Some((owner, annotation)) = selected_region() else {
                status.set("Select an XY area annotation".into());
                return;
            };
            let Some(owner) = layers.iter().find(|layer| layer.instance_id == owner) else {
                status.set("The annotation image is unavailable".into());
                return;
            };
            let geometry = match region_in_source(annotation, owner, source) {
                Ok(geometry) => geometry,
                Err(message) => {
                    status.set(message.into());
                    return;
                }
            };
            (None, serde_json::to_value(geometry).ok())
        } else {
            let mut xyz = workspace.crosshair.get_untracked().map(f64::from);
            if source.layer_id != 0 {
                if source.deformation.is_some() {
                    status.set("Use the spectral image as reference for a deformable layer".into());
                    return;
                }
                xyz = source
                    .transform
                    .world_to_voxel(reference.transform.voxel_to_world(xyz));
            }
            if xyz[..2]
                .iter()
                .any(|value| !value.is_finite() || *value < -0.5)
            {
                status.set("The crosshair is outside the spectral image".into());
                return;
            }
            (Some([xyz[0].round() as u32, xyz[1].round() as u32]), None)
        };
        let query = SpectrumQuery {
            pixel,
            geometry,
            mobility: mobility.get_untracked(),
        };
        request_id.update_value(|value| *value = value.wrapping_add(1));
        let generation = request_id.get_value();
        status.set("Reading spectrum…".into());
        result.set(None);
        spawn_local(async move {
            let response = match route_target::<DatasetSpectrum>(
                context.origin(),
                &DatasetPath { dataset },
                &NoParameters {},
            ) {
                Ok(target) => post_route(&target, &query)
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };
            if context.accepts() && request_id.try_get_value() == Some(generation) {
                status.set(String::new());
                result.set(Some(response));
            }
        });
    };
    view! {
        <section class="pane spectrum-pane" style="overflow:auto;padding:12px">
            <h3>"Spectrum"</h3>
            <details class="pane-menu">
                <summary aria-label="Spectrum pane options">"…"</summary>
                <div class="pane-menu-popover">
                    <super::pane_slot_controls::PaneSlotControls pane=Signal::derive(move || pane)/>
                </div>
            </details>
            <div class="row">
                <label>"Image"
                    <select aria-label="Spectrum image"
                        prop:value=move || source_layer.get().to_string()
                        on:change=move |event| {
                            if let Ok(layer) = event_target_value(&event).parse() {
                                source_layer.set(layer);
                                request_id.update_value(|value| *value = value.wrapping_add(1));
                                result.set(None);
                                status.set(String::new());
                            }
                        }>
                        {move || workspace.layers.with(|layers| layers.iter().map(|layer| {
                            let id = layer.layer_id;
                            view! { <option value=id.to_string() selected=move || source_layer.get() == id>{layer.name.clone()}</option> }
                        }).collect_view())}
                    </select>
                </label>
                <button class="plain-button" on:click=move |_| sample(false)>"At crosshair"</button>
                <button class="plain-button" disabled=move || selected_region().is_none()
                    on:click=move |_| sample(true)>"Selected region"</button>
                <label><input type="checkbox" prop:checked=move || mobility.get()
                    on:change=move |event| mobility.set(event_target_checked(&event))/>" Ion mobility"</label>
            </div>
            <div role="status">{move || status.get()}</div>
            {move || match result.get() {
                Some(Ok(spectrum)) if spectrum.pixels > 0 => view! {
                    <p>{format!("{} acquired pixels", spectrum.pixels)}</p>
                    {spectrum_plot(spectrum)}
                }.into_any(),
                Some(Ok(_)) => view! { <p>"No acquired pixels in selection"</p> }.into_any(),
                Some(Err(message)) => view! { <p role="alert">{message}</p> }.into_any(),
                None => view! { <p>"Place the crosshair or select an area annotation."</p> }.into_any(),
            }}
        </section>
    }
}

fn region_in_source(
    annotation: Annotation,
    owner: &LayerChannelSummary,
    source: &LayerChannelSummary,
) -> Result<Geometry, &'static str> {
    if owner.layer_id == source.layer_id {
        return Ok(annotation.geometry);
    }
    if owner.deformation.is_some() || source.deformation.is_some() {
        return Err("Use an annotation on the spectral image for deformable layers");
    }
    let z = f64::from(annotation.plane.z);
    let mut baseline_z = None::<f64>;
    let mut map_ring = |ring: &Vec<[f64; 2]>| {
        ring.iter()
            .map(|&[x, y]| {
                let world = owner.transform.voxel_to_world([x - 0.5, y - 0.5, z]);
                let [x, y, z] = source.transform.world_to_voxel(world);
                if (z - *baseline_z.get_or_insert(z)).abs() > 0.1 {
                    return Err("The annotated plane is oblique to the spectral image");
                }
                Ok([x + 0.5, y + 0.5])
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let polygons = annotation
        .geometry
        .polygons()
        .into_iter()
        .map(|rings| {
            rings
                .iter()
                .map(&mut map_ring)
                .collect::<Result<Vec<_>, _>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Geometry::MultiPolygon(polygons))
}

fn spectrum_plot(spectrum: SpectrumResponse) -> AnyView {
    let (axis, x_label) = spectrum
        .wavelength
        .as_ref()
        .map_or((&spectrum.mz, "m/z"), |wavelength| {
            (wavelength, "Wavelength (nm)")
        });
    let span = |axis: &[f64]| -> Option<(f64, f64)> { Some((*axis.first()?, *axis.last()?)) };
    let Some((lo, hi)) = span(axis) else {
        return view! { <p>"No signal in selection"</p> }.into_any();
    };
    let peak = spectrum
        .intensity
        .iter()
        .copied()
        .fold(0.0, f64::max)
        .max(f64::MIN_POSITIVE);
    let mut paths = Vec::new();
    let mut y_label = "Mean intensity";
    if let Some(mobility) = &spectrum.mobility {
        y_label = "Ion mobility";
        let dx = 530.0 / axis.len() as f64;
        let dy = 250.0 / mobility.len() as f64;
        let mut bands = vec![String::new(); 24];
        for (i, &v) in spectrum
            .intensity
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0.0)
        {
            let x = 50.0 + (i % axis.len()) as f64 * dx;
            let y = 260.0 - (i / axis.len() + 1) as f64 * dy;
            let color = ((v / peak).sqrt() * 23.0).clamp(0.0, 23.0) as usize;
            let _ = write!(bands[color], "M{x:.3},{y:.3}h{dx:.3}v{dy:.3}h-{dx:.3}z");
        }
        for (i, d) in bands.into_iter().enumerate() {
            paths.push(
                view! { <path d=d fill=format!("hsl({}, 85%, {}%)", 260-i*8, 24+i*2)/> }.into_any(),
            );
        }
    } else {
        let mut d = String::new();
        for (index, (&xv, &v)) in axis.iter().zip(&spectrum.intensity).enumerate() {
            let x = if hi > lo {
                50.0 + (xv - lo) / (hi - lo) * 530.0
            } else {
                315.0
            };
            let y = 260.0 - (v / peak).clamp(0.0, 1.0) * 250.0;
            if spectrum.wavelength.is_some() {
                let cmd = if index == 0 { 'M' } else { 'L' };
                let _ = write!(d, "{cmd}{x:.3},{y:.3}");
            } else {
                let _ = write!(d, "M{x:.3},260V{y:.3}");
            }
        }
        paths.push(view! { <path d=d stroke="#57c3e5" fill="none"/> }.into_any());
    }
    let top = spectrum
        .mobility
        .as_ref()
        .and_then(|axis| axis.last().copied())
        .unwrap_or(peak);
    let bottom = spectrum
        .mobility
        .as_ref()
        .and_then(|axis| axis.first().copied())
        .unwrap_or(0.0);
    view! {
        <svg viewBox="0 0 600 325" role="img" aria-label="Spectrum plot" style="width:100%;max-height:85%;color:#e6e9ed">
            <path d="M50,10V260H580" fill="none" stroke="currentColor"/>
            {paths}
            <g fill="currentColor" font-size="12">
                <text x="50" y="280">{format!("{lo:.2}")}</text>
                <text x="580" y="280" text-anchor="end">{format!("{hi:.2}")}</text>
                <text x="315" y="305" text-anchor="middle">{x_label}</text>
                <text x="46" y="18" text-anchor="end">{format!("{top:.3}")}</text>
                <text x="46" y="260" text-anchor="end">{format!("{bottom:.3}")}</text>
                <text x="12" y="140" transform="rotate(-90 12 140)" text-anchor="middle">{y_label}</text>
            </g>
        </svg>
    }.into_any()
}
