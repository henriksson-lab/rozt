use crate::api::{
    collection_object_crop_url, ChannelSummary, CollectionColorEncoding, CollectionColumnRole,
    CollectionColumnScope, CollectionColumnType, DatasetImageDescriptor, EmbeddingPoint,
    EmbeddingSample, LabelSummary, LayerChannelSummary, ObjectRef,
};
use crate::api::{render, OrthogonalPlane as Plane};
use crate::app::application::session::Session;
use crate::app::core::job_support::format_job_timestamp;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::features::analysis::model::{
    AnalysisHistogramMode, AnalysisLabelPreference, Embedding3dTransform, EmbeddingCanvasTransform,
    EmbeddingProjector, ImageViewState, PlanePaneController,
};
use crate::app::services::analysis_store::AnalysisImageRequestKey;
use crate::app::services::http_client::get_route_abortable;
use crate::app::services::image_view::PendingImageView;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::raw_plane_pipeline::{RawLabelLayer, RawPlaneState};
use crate::app::view::channel_components::{ChannelColorPicker, ContrastRange};
use crate::app::view::metadata_components::metadata_property_text;
use crate::app::view::raw_plane_components::RawPlaneSurface;
use crate::app::view::workspace_components::format_gate_axis_value;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;

fn analysis_image_request_key(
    origin: String,
    connection_generation: u64,
    object: &ObjectRef,
    catalog: &crate::catalog::CatalogStore,
) -> Result<AnalysisImageRequestKey, String> {
    let record = if let Some(authority) = &object.authority {
        catalog.records.iter().find(|record| {
            record.id == authority.dataset_id
                && record.source_id == authority.source_id
                && record.publication_version == authority.publication
                && record.source_revision() == authority.source_revision
        })
    } else {
        // Explicit decode adapter for collections created before source-qualified authority.
        // A moved or duplicated locator is unsafe: never choose the first catalog match.
        let mut candidates = catalog.records.iter().filter(|record| {
            record.id.as_str() == object.dataset_id.0
                || record
                    .legacy_names
                    .iter()
                    .any(|name| name == &object.dataset_id.0)
        });
        let candidate = candidates.next();
        if candidates.next().is_some() {
            return Err(format!(
                "Legacy collection dataset {:?} is ambiguous; rebuild the collection to pin its source",
                object.dataset_id.0
            ));
        }
        candidate
    }
    .ok_or_else(|| {
        if object.authority.is_some() {
            "The collection's pinned image publication is no longer available".to_owned()
        } else {
            format!(
                "Legacy collection dataset {:?} does not resolve uniquely in this catalog",
                object.dataset_id.0
            )
        }
    })?;
    let source_revision = object
        .authority
        .as_ref()
        .map(|authority| authority.source_revision.clone())
        .unwrap_or_else(|| record.source_revision());
    Ok(AnalysisImageRequestKey {
        origin,
        connection_generation,
        source_id: record.source_id.clone(),
        dataset_id: record.id.as_str().to_owned(),
        publication: record.publication_version.get(),
        source_revision,
    })
}

fn set_analysis_descriptor_display(
    image: &DatasetImageDescriptor,
    automatic: bool,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    display_epoch: RwSignal<u64>,
) {
    let defaults = image.layers.clone();
    let (next_layers, next_windows) = if automatic || layers.get_untracked().is_empty() {
        let windows = super::display_state::default_windows(&defaults);
        (defaults, windows)
    } else {
        super::display_state::preserve_analysis_display(
            &layers.get_untracked(),
            &windows.get_untracked(),
            defaults,
        )
    };
    layers.set(next_layers);
    windows.set(next_windows);
    display_epoch.update(|epoch| *epoch = epoch.wrapping_add(1));
}

#[component]
fn AnalysisChannelRow(
    layer_id: u64,
    channel: ChannelSummary,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
) -> impl IntoView {
    let index = channel.source_index;
    let name = channel
        .label
        .clone()
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| format!("Channel {}", index + 1));
    let state = RwSignal::new(channel.to_input());
    let initial_window = windows
        .get_untracked()
        .get(&(layer_id, index))
        .copied()
        .unwrap_or([channel.window_start, channel.window_end]);
    let window = RwSignal::new(initial_window);
    let bound = if channel.window_end <= 255.0 {
        255.0
    } else if channel.window_end <= 4_095.0 {
        4_095.0
    } else if channel.window_end <= 65_535.0 {
        65_535.0
    } else {
        channel.window_end.max(1.0)
    };
    let commit_state = move || {
        let next = state.get_untracked();
        layers.update(|all| {
            if let Some(channel) = all
                .iter_mut()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter_mut()
                        .find(|channel| channel.source_index == index)
                })
            {
                channel.enabled = next.enabled;
                channel.color_srgb = next.color_srgb;
                channel.opacity = next.opacity;
                channel.inverted = next.inverted;
            }
        });
    };
    view! {
        <div class="analysis-channel-row">
            <div class="channel-header">
                <input type="checkbox" prop:checked=move || state.get().enabled
                    on:change=move |ev| { state.update(|value| value.enabled = event_target_checked(&ev)); commit_state(); }/>
                <span class="channel-name">{name.clone()}</span>
                <ChannelColorPicker label=name state=state commit=Callback::new(move |_| commit_state())/>
            </div>
            <Show when=move || state.get().enabled>
                <ContrastRange label="Contrast" window=window bound=bound commit=Callback::new(move |value| {
                    windows.update(|all| { all.insert((layer_id, index), value); });
                })/>
                <label class="slider-row"><span>"Opacity"</span><input type="range" min="0" max="100"
                    prop:value=move || (state.get().opacity * 100.0).round().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                            state.update(|current| current.opacity = value / 100.0);
                            commit_state();
                        }
                    }/><span class="slider-value">{move || format!("{:.0}%", state.get().opacity * 100.0)}</span></label>
            </Show>
        </div>
    }
}

#[component]
fn AnalysisRawPlaneCanvas(controller: PlanePaneController) -> impl IntoView {
    let session = expect_context::<Session>();
    let plane = controller.plane();
    let image = controller.image();
    let descriptor = image.descriptor();
    let dataset_route = image.dataset_route();
    let layers = image.layers();
    let windows = image.windows();
    let focus = image.focus();
    let zoom = image.zoom();
    let cut = image.cut();
    let timepoint = image.timepoint();
    let label_summaries = image.label_summaries();
    let label_preferences = image.label_preferences();
    let authority = crate::dataset_workspace::DatasetAuthority {
        origin: session.origin.get_untracked(),
        source_id: descriptor.source_id.clone(),
        dataset_id: newvolim_protocol::CanonicalDatasetId::new(descriptor.dataset_id.clone())
            .expect("descriptor dataset id is canonical"),
        publication: descriptor.publication,
        source_revision: descriptor.source_revision.clone(),
    };
    session
        .resources
        .bind_dataset(authority.clone(), descriptor.clone());
    let (cache, label_cache, source_plan_cache) = session
        .resources
        .dataset_caches(&authority)
        .expect("bound resource");
    let pane_owner = StoredValue::new_local(crate::lifecycle::CancellationSource::new());
    on_cleanup(move || pane_owner.with_value(|owner| owner.cancel()));
    let pane_generation = js_sys::Date::now() as u64;
    let descriptor = StoredValue::new(descriptor);
    let source = Signal::derive_local(move || {
        let descriptor = descriptor.get_value();
        let preferences = label_preferences.get();
        let labels = label_summaries
            .get()
            .into_iter()
            .filter_map(|summary| {
                let preference = preferences.get(&summary.name).copied().unwrap_or_default();
                preference.visible.then_some(RawLabelLayer {
                    summary,
                    opacity: preference.opacity as f32,
                    outline: preference.outline,
                    isolate: false,
                    selected: HashSet::new(),
                    hovered: HashSet::new(),
                    color_domain: None,
                    identity_generation: None,
                })
            })
            .collect();
        let _ = session.layout_tick.get();
        Some((
            RawPlaneState {
                tab_id: crate::dataset_workspace::DatasetTabId {
                    authority: authority.clone(),
                    tab_generation: std::num::NonZeroU64::new(pane_generation.max(1))
                        .expect("analysis pane generation is nonzero"),
                },
                origin: session.origin.get_untracked(),
                dataset: dataset_route.clone(),
                canonical_dataset_id: newvolim_protocol::CanonicalDatasetId::new(
                    descriptor.dataset_id.clone(),
                )
                .ok()?,
                publication: descriptor.publication,
                source_revision: descriptor.source_revision,
                render_client: render::render_client()?,
                label_content_revision: 0,
                label_presentation_revision: 0,
                shape_xyz: descriptor.voxel_shape_xyz,
                pyramid_shapes_xyz: descriptor.pyramid_shapes_xyz,
                spacing_xyz: descriptor.voxel_spacing_xyz,
                layers: layers.get(),
                windows: windows.get(),
                focus: focus.get(),
                zoom: zoom.get(),
                timepoint: timepoint.get(),
                batch_generation: pane_generation,
                render_stream: newvolim_protocol::RenderStreamId::analysis_pane(
                    controller.pane_id().0,
                ),
                owner_token: Some(pane_owner.with_value(|owner| owner.token())),
                cache: cache.clone(),
                labels,
                label_cache: label_cache.clone(),
                source_plan_cache: source_plan_cache.clone(),
            },
            cut.get(),
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

#[component]
fn ImagePaneCore(controller: PlanePaneController) -> impl IntoView {
    let session = expect_context::<Session>();
    let pane_id = controller.pane_id();
    let image_controller = controller.clone();
    let image = controller.image();
    let descriptor = image.descriptor();
    let focus = image.focus();
    let zoom = image.zoom();
    let cut = image.cut();
    let descriptor = StoredValue::new(descriptor);
    let node_ref = NodeRef::<leptos::html::Div>::new();
    let layout_tick = RwSignal::new(0_u32);
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(0).await;
        layout_tick.update(|tick| *tick = tick.wrapping_add(1));
    });
    let viewport = move || -> Option<PlaneViewport> {
        let _ = layout_tick.get();
        let _ = session.layout_tick.get();
        let _ = session
            .resources
            .presentation()
            .analysis_split_ratio()
            .get();
        let pane = node_ref.get()?;
        let rect = pane.get_bounding_client_rect();
        let descriptor = descriptor.get_value();
        PlaneViewport::new(
            Plane::Xy,
            cut.get(),
            [rect.width(), rect.height()],
            descriptor.voxel_shape_xyz,
            descriptor.voxel_spacing_xyz,
            focus.get(),
            zoom.get(),
        )
    };
    let drag = StoredValue::new(None::<(i32, i32, [f64; 3])>);
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        drag.set_value(Some((ev.client_x(), ev.client_y(), focus.get_untracked())));
        if let Some(target) = ev
            .current_target()
            .and_then(|value| value.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some((x, y, start)) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            return;
        }
        if let Some(current) = viewport() {
            let start_viewport = PlaneViewport::new(
                current.plane,
                current.cut,
                current.pane_size,
                current.shape_xyz,
                current.spacing_xyz,
                start,
                current.zoom,
            )
            .expect("the current viewport geometry is valid");
            focus.set(
                start_viewport
                    .focus_after_pan([f64::from(ev.client_x() - x), f64::from(ev.client_y() - y)]),
            );
        }
        ev.prevent_default();
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        zoom.update(|value| *value = (*value * (-ev.delta_y() * 0.0015).exp()).max(0.05));
        ev.prevent_default();
    };
    let scale_bar = move || {
        let descriptor = descriptor.get_value();
        viewport()?.scale_bar(&descriptor.spatial_units_xyz)
    };
    view! {
        <div class="image-pane-core" data-pane-id=pane_id.0 node_ref=node_ref
            on:pointerdown=on_down on:pointermove=on_move
            on:pointerup=move |_| drag.set_value(None) on:pointercancel=move |_| drag.set_value(None)
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default() on:wheel=on_wheel>
            <AnalysisRawPlaneCanvas controller=image_controller/>
            <div class="image-pane-status">{move || {
                if descriptor.get_value().voxel_shape_xyz[2] > 1 {
                    format!("XY · Z {}", cut.get())
                } else {
                    "XY".to_owned()
                }
            }}</div>
            <div class="scale-bar-row">
                {move || scale_bar().map(|(width, label)| view! {
                    <div class="scale-bar" style:width=format!("{width}px")><span>{label}</span></div>
                })}
            </div>
        </div>
    }
}

pub(super) fn source_object_pane() -> impl IntoView {
    let session = expect_context::<Session>();
    let descriptor = RwSignal::new(None::<DatasetImageDescriptor>);
    let layers = RwSignal::new(Vec::<LayerChannelSummary>::new());
    let windows = RwSignal::new(HashMap::<(u64, usize), [f64; 2]>::new());
    let label_summaries = RwSignal::new(Vec::<LabelSummary>::new());
    let label_preferences = RwSignal::new(HashMap::<String, AnalysisLabelPreference>::new());
    let labels_loading = RwSignal::new(false);
    let labels_error = RwSignal::new(None::<String>);
    let automatic_display = RwSignal::new(true);
    let display_epoch = RwSignal::new(0_u64);
    let focus = RwSignal::new([0.0; 3]);
    let zoom = RwSignal::new(1.0_f64);
    let cut = RwSignal::new(0_u32);
    let timepoint = RwSignal::new(0_u32);
    let pane_id = session.allocate_pane_id();
    let requested_dataset = StoredValue::new(None::<AnalysisImageRequestKey>);
    let feature_request = RequestAuthority::<AnalysisImageRequestKey>::new();
    let descriptor_request = RequestAuthority::<AnalysisImageRequestKey>::new();
    on_cleanup({
        let feature_request = feature_request.clone();
        let descriptor_request = descriptor_request.clone();
        move || {
            feature_request.retire();
            descriptor_request.retire();
        }
    });
    let descriptor_error = RwSignal::new(None::<String>);
    let descriptor_retry = RwSignal::new(0_u32);
    let fitted_object = StoredValue::new(None::<ObjectRef>);

    let fit_selected = move || {
        let (Some(point), Some(image)) = (
            session.analysis.selected_object.get_untracked(),
            descriptor.get_untracked(),
        ) else {
            return;
        };
        let locator = point.locator;
        focus.set(locator.centroid_xyz);
        cut.set(
            locator.centroid_xyz[2]
                .round()
                .clamp(0.0, f64::from(image.voxel_shape_xyz[2].saturating_sub(1)))
                as u32,
        );
        timepoint.set(
            point
                .object
                .timepoint
                .unwrap_or(0)
                .min(image.timepoint_count.saturating_sub(1)),
        );
        let object_width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0]).max(1.0) * 1.5;
        let object_height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1]).max(1.0) * 1.5;
        zoom.set(
            (f64::from(image.voxel_shape_xyz[0]) / object_width)
                .min(f64::from(image.voxel_shape_xyz[1]) / object_height)
                .max(0.05),
        );
        fitted_object.set_value(Some(point.object));
    };

    Effect::new(move |_| {
        let _ = descriptor_retry.get();
        let Some(point) = session.analysis.selected_object.get() else {
            descriptor.set(None);
            descriptor_error.set(None);
            label_summaries.set(Vec::new());
            labels_loading.set(false);
            labels_error.set(None);
            requested_dataset.set_value(None);
            return;
        };
        let origin = session.origin.get();
        let request_key = match analysis_image_request_key(
            origin,
            session.request_authority().connection_generation(),
            &point.object,
            &session.catalog.get(),
        ) {
            Ok(key) => key,
            Err(message) => {
                feature_request.retire();
                descriptor_request.retire();
                requested_dataset.set_value(None);
                descriptor.set(None);
                labels_loading.set(false);
                descriptor_error.set(Some(message));
                return;
            }
        };
        let dataset_route = request_key.route_token();
        if requested_dataset.get_value().as_ref() != Some(&request_key) {
            feature_request.retire();
            descriptor_request.retire();
            requested_dataset.set_value(Some(request_key.clone()));
            descriptor.set(None);
            descriptor_error.set(None);
            label_summaries.set(Vec::new());
            labels_loading.set(true);
            labels_error.set(None);
            let feature_target = crate::api::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetFeatures,
            >(
                &request_key.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset_route.clone(),
                },
                &newvolim_protocol::NoParameters {},
            );
            let Ok(feature_ticket) = feature_request.issue(request_key.clone()) else {
                return;
            };
            let feature_authority = feature_request.clone();
            spawn_local(async move {
                match match feature_target {
                    Ok(target) => get_route_abortable(&target, feature_ticket.signal()).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(manifest) if feature_authority.finish(&feature_ticket) => {
                        // Preferences deliberately live outside this dataset's summaries. A
                        // same-named label therefore inherits its previous display choices.
                        label_preferences.update(|preferences| {
                            for summary in &manifest.labels {
                                preferences.entry(summary.name.clone()).or_default();
                            }
                        });
                        label_summaries.set(manifest.labels);
                        labels_loading.set(false);
                    }
                    Ok(_) => {}
                    Err(message) if feature_authority.finish(&feature_ticket) => {
                        labels_loading.set(false);
                        labels_error.set(Some(message.to_string()));
                    }
                    Err(_) => {}
                }
            });
            let analysis_origin = request_key.origin.clone();
            let descriptor_key = request_key.clone();
            let cached = session.analysis.cached_image_descriptor(&descriptor_key);
            if let Some(cached) = cached {
                set_analysis_descriptor_display(
                    &cached,
                    automatic_display.get_untracked(),
                    layers,
                    windows,
                    display_epoch,
                );
                descriptor.set(Some(cached));
            } else {
                let target = crate::api::core::route_target::<
                    newvolim_api_contracts::endpoints::DatasetImageDescriptor,
                >(
                    &analysis_origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset_route.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                );
                let Ok(descriptor_ticket) = descriptor_request.issue(request_key) else {
                    return;
                };
                let descriptor_authority = descriptor_request.clone();
                spawn_local(async move {
                    match match target {
                        Ok(target) => {
                            get_route_abortable(&target, descriptor_ticket.signal()).await
                        }
                        Err(error) => Err(error.into()),
                    } {
                        Ok(image) if descriptor_authority.finish(&descriptor_ticket) => {
                            let matches = descriptor_key
                                .dataset_authority()
                                .is_ok_and(|authority| authority.matches_descriptor(&image));
                            if !matches {
                                session
                                    .fail("Image descriptor authority did not match its request");
                                return;
                            }
                            session.analysis.apply(
                                crate::app::services::analysis_store::AnalysisCommand::ImageDescriptorCached {
                                    key: descriptor_key,
                                    descriptor: image.clone(),
                                },
                            );
                            set_analysis_descriptor_display(
                                &image,
                                automatic_display.get_untracked(),
                                layers,
                                windows,
                                display_epoch,
                            );
                            descriptor.set(Some(image));
                        }
                        Ok(_) => {}
                        Err(message) if descriptor_authority.finish(&descriptor_ticket) => {
                            descriptor_error.set(Some(message.to_string()));
                            session.fail(message.to_string());
                        }
                        Err(_) => {}
                    }
                });
            }
        }
        if descriptor.get().is_some() && fitted_object.get_value().as_ref() != Some(&point.object) {
            fit_selected();
        }
    });

    view! {
        <Show when=move || session.analysis.selected_object.get().is_some() fallback=|| view! {
            <p>"Select a point in the embedding to inspect its source object."</p>
        }>
            {move || {
                let point = session.analysis.selected_object.get()?;
                let collection = session.analysis.selected_collection.get()?;
                let collection_id = collection.id.0.clone();
                let collection_created_at_ms = collection.provenance.created_at_ms;
                let dataset = point.object.dataset_id.0.clone();
                let open_dataset = point.object.authority.as_ref()
                    .map(|authority| crate::catalog::CatalogDatasetKey {
                        source_id: authority.source_id.clone(),
                        dataset_id: authority.dataset_id.clone(),
                    }).or_else(|| requested_dataset.get_value().and_then(|key| Some(crate::catalog::CatalogDatasetKey {
                        source_id: key.source_id,
                        dataset_id: newvolim_protocol::CanonicalDatasetId::new(key.dataset_id).ok()?,
                    })));
                let open_dataset_disabled = open_dataset.clone();
                let open_dataset_click = open_dataset;
                let open_authority = requested_dataset
                    .get_value()
                    .and_then(|key| key.dataset_authority().ok());
                let open_authority_disabled = open_authority.clone();
                let gallery_collection_id = StoredValue::new(collection_id);
                let image_metadata = collection.sources.iter()
                    .find(|source| source.dataset_id == point.object.dataset_id)
                    .map(|source| source.image_metadata.iter().map(|(key, value)| {
                        let label = value.display_name().unwrap_or(key).to_owned();
                        let mut text = metadata_property_text(value);
                        if let Some(unit) = value.unit() { text.push(' '); text.push_str(unit); }
                        (label, text)
                    }).collect::<Vec<_>>())
                    .unwrap_or_default();
                let has_image_metadata = !image_metadata.is_empty();
                let image_metadata = StoredValue::new(image_metadata);
                Some(view! {
                    <div class="source-object-heading">
                        <span><strong>{dataset}</strong>{format!(" · object {}", point.object.object_id)}</span>
                        <button class="plain-button" disabled=move || descriptor.get().is_none() || open_dataset_disabled.is_none() || open_authority_disabled.is_none() on:click=move |_| {
                            if let (Some(_image), Some(dataset), Some(authority)) = (descriptor.get_untracked(), open_dataset_click.clone(), open_authority.clone()) {
                                session.open_from_image_view(PendingImageView {
                                    dataset, authority, focus: focus.get_untracked(), zoom: zoom.get_untracked(),
                                    cut: cut.get_untracked(), timepoint: timepoint.get_untracked(),
                                    layers: layers.get_untracked(), windows: windows.get_untracked(),
                                });
                            }
                        }>"Open dataset"</button>
                    </div>
                    <div class="source-image-toolbar">
                        <button class="plain-button" on:click=move |_| fit_selected()>"Fit object"</button>
                        <button class="plain-button" class:active=move || automatic_display.get()
                            aria-pressed=move || automatic_display.get().to_string()
                            title="Use each source image's own channel colors and contrast"
                            on:click=move |_| {
                                let enabled = !automatic_display.get_untracked();
                                automatic_display.set(enabled);
                                if enabled {
                                    if let Some(image) = descriptor.get_untracked() {
                                        set_analysis_descriptor_display(
                                            &image, true, layers, windows, display_epoch,
                                        );
                                    }
                                }
                            }>"Auto color"</button>
                        <Show when=move || descriptor.get().is_some_and(|image| image.voxel_shape_xyz[2] > 1)>
                            <button class="plain-button" on:click=move |_| cut.update(|value| *value = value.saturating_sub(1))>"− Z"</button>
                            <input type="range" aria-label="Z plane" min="0" max=move || descriptor.get().map(|image| image.voxel_shape_xyz[2].saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || cut.get().to_string() on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { cut.set(value); }/>
                            <button class="plain-button" on:click=move |_| if let Some(image) = descriptor.get_untracked() {
                                cut.update(|value| *value = value.saturating_add(1).min(image.voxel_shape_xyz[2].saturating_sub(1)));
                            }>"Z +"</button>
                            <span>{move || format!("Z {}", cut.get())}</span>
                        </Show>
                        <Show when=move || descriptor.get().is_some_and(|image| image.timepoint_count > 1)>
                            <span>"T"</span>
                            <input type="range" aria-label="Timepoint" min="0"
                                max=move || descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || timepoint.get().to_string()
                                on:input=move |ev| {
                                    let parsed: Result<u32, _> = event_target_value(&ev).parse();
                                    if let (Ok(value), Some(image)) = (parsed, descriptor.get_untracked()) {
                                        timepoint.set(value.min(image.timepoint_count.saturating_sub(1)));
                                    }
                                }/>
                            <span>{move || format!("{} / {}", timepoint.get(), descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0))}</span>
                        </Show>
                        <span>{move || format!("{:.2}×", zoom.get())}</span>
                    </div>
                    <Show when=move || descriptor.get().is_some() fallback=move || view! {
                        <div class="analysis-loading">
                            {move || if let Some(message) = descriptor_error.get() {
                                view! {
                                    <div class="source-image-error" role="alert">
                                        <span>{message}</span>
                                        <button class="plain-button" on:click=move |_| {
                                            requested_dataset.set_value(None);
                                            descriptor_error.set(None);
                                            descriptor_retry.update(|value| *value = value.wrapping_add(1));
                                        }>"Retry"</button>
                                    </div>
                                }.into_any()
                            } else {
                                view! { <><span class="busy">"●"</span>" Loading source image…"</> }.into_any()
                            }}
                        </div>
                    }>
                        {move || descriptor.get().map(|descriptor| view! {
                            <ImagePaneCore controller={PlanePaneController::new(
                                pane_id,
                                Plane::Xy,
                                ImageViewState::new(
                                    descriptor,
                                    requested_dataset
                                        .get_value()
                                        .map(|key| key.route_token())
                                        .unwrap_or_default(),
                                    layers,
                                    windows,
                                    focus,
                                    zoom,
                                    cut,
                                    timepoint,
                                    label_summaries,
                                    label_preferences,
                                ),
                            )}/>
                        })}
                    </Show>
                    <details class="analysis-channels">
                        <summary>{move || format!("Channels ({})", layers.get().iter().map(|layer| layer.channels.len()).sum::<usize>())}</summary>
                        <For each=move || { layers.get().into_iter().flat_map(|layer| {
                            let epoch = display_epoch.get();
                            let id = layer.layer_id;
                            layer.channels.into_iter().map(move |channel| (epoch, id, channel))
                        }).collect::<Vec<_>>() } key=|(epoch, layer, channel)| (*epoch, *layer, channel.source_index)
                            children=move |(_, layer, channel)| view! { <AnalysisChannelRow layer_id=layer channel=channel layers=layers windows=windows/> }/>
                    </details>
                    <details class="analysis-labels">
                        <summary>{move || if labels_loading.get() {
                            "Labels (loading…)".to_owned()
                        } else {
                            format!("Labels ({})", label_summaries.get().len())
                        }}</summary>
                        {move || labels_error.get().map(|message| view! { <div class="warning">{message}</div> })}
                        <For each=move || label_summaries.get() key=|summary| summary.name.clone()
                            children=move |summary| {
                                let name = summary.name.clone();
                                let visible_read = name.clone();
                                let visible_write = name.clone();
                                let opacity_read = name.clone();
                                let opacity_write = name.clone();
                                let outline_read = name.clone();
                                let outline_write = name.clone();
                                view! {
                                    <div class="analysis-label-row">
                                        <label class="analysis-label-title">
                                            <input type="checkbox"
                                                prop:checked=move || label_preferences.get().get(&visible_read).copied().unwrap_or_default().visible
                                                on:change=move |ev| label_preferences.update(|preferences| {
                                                    preferences.entry(visible_write.clone()).or_default().visible = event_target_checked(&ev);
                                                })/>
                                            <span>{name}</span>
                                        </label>
                                        <label class="slider-row"><span>"Opacity"</span>
                                            <input type="range" min="0" max="100"
                                                prop:value=move || (label_preferences.get().get(&opacity_read).copied().unwrap_or_default().opacity * 100.0).round().to_string()
                                                on:input=move |ev| {
                                                    if let Ok(value) = event_target_value(&ev).parse::<f64>() {
                                                        label_preferences.update(|preferences| {
                                                            preferences.entry(opacity_write.clone()).or_default().opacity = (value / 100.0).clamp(0.0, 1.0);
                                                        });
                                                    }
                                                }/>
                                        </label>
                                        <label><input type="checkbox"
                                            prop:checked=move || label_preferences.get().get(&outline_read).copied().unwrap_or_default().outline
                                            on:change=move |ev| label_preferences.update(|preferences| {
                                                preferences.entry(outline_write.clone()).or_default().outline = event_target_checked(&ev);
                                            })/>" Outlines"</label>
                                    </div>
                                }
                            }/>
                    </details>
                    <dl class="source-object-details">
                        <dt>"Table"</dt><dd>{point.object.table_id.0}</dd>
                        <dt>"Identity"</dt><dd>{point.object.identity_domain.0}</dd>
                        <dt>"Centre"</dt><dd>{format!("{:.1}, {:.1}, {:.1}", point.locator.centroid_xyz[0], point.locator.centroid_xyz[1], point.locator.centroid_xyz[2])}</dd>
                    </dl>
                    <Show when=move || has_image_metadata>
                        <dl class="source-object-details source-image-metadata">
                            <For each=move || image_metadata.get_value() key=|(label, _)| label.clone()
                                children=|(label, value)| view! { <dt>{label}</dt><dd>{value}</dd> }/>
                        </dl>
                    </Show>
                    {move || session.analysis.located_object.get().and_then(|located| located.stale.then(|| view! {
                        <div class="warning">"Source measurements changed after this collection was built. Rebuild this source partition before bulk operations."</div>
                    }))}
                    <Show when=move || { session.analysis.selected_objects.get().len() > 1 }>
                        <div class="analysis-crop-gallery">
                            <strong>{move || format!("{} selected", session.analysis.selected_objects.get().len())}</strong>
                            <div><For each=move || { session.analysis.selected_objects.get().into_iter().take(24).collect::<Vec<_>>() } key=|point| point.object.clone() children=move |point| {
                                let object = point.object.clone();
                                let label = format!("{} · {}", object.dataset_id.0, object.object_id);
                                let url = collection_object_crop_url(&session.origin.get_untracked(), &gallery_collection_id.get_value(), collection_created_at_ms, &object, &point.source_revision, 256, [0.0, 1.0], false);
                                view! { <button title=label on:click=move |_| session.select_analysis_point(point.clone(), false)><img src=url alt="Selected object crop"/></button> }
                            }/></div>
                        </div>
                    </Show>
                })
            }}
        </Show>
    }
}
