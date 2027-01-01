use newvolim_protocol::ImageMetadataPropertyExt;
use crate::app::application::session::analysis_inspector_controller::{
    AnalysisInspectorCommand, AnalysisInspectorController,
};
use crate::app::application::session::Session;
use crate::app::core::job_support::format_job_timestamp;
use crate::app::features::analysis::model::{
    AnalysisHistogramMode, Embedding3dTransform, EmbeddingCanvasTransform, EmbeddingProjector,
    ImageViewState, PlanePaneController,
};
use crate::app::services::image_view::PendingImageView;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::app::services::raw_plane_pipeline::{RawLabelLayer, RawPlaneContent, RawPlaneState};
use crate::app::view::channel_components::{ChannelColorPicker, ContrastRange};
use crate::app::view::metadata_components::metadata_property_text;
use crate::app::view::plane_gl_renderer::{PlaneGlWorkspace, PlaneGlWorkspaceCanvas};
use crate::app::view::slice_pane::{
    wheel_zoom, SliceNavigationGesture, SlicePaneCapabilities, SlicePaneChrome,
    SlicePaneImageSource, SlicePaneSurface,
};
use crate::app::view::workspace_components::format_gate_axis_value;
use crate::transport::collections::collection_object_crop_url;
use crate::transport::render;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    ChannelSummary, CollectionColorEncoding, CollectionColumnRole, CollectionColumnScope,
    CollectionColumnType, EmbeddingPoint, EmbeddingSample, LayerChannelSummary,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wasm_bindgen::prelude::*;

#[component]
fn AnalysisChannelRow(
    layer_id: u64,
    channel: ChannelSummary,
    inspector: AnalysisInspectorController,
    windows: ReadSignal<HashMap<(u64, u32), [f64; 2]>>,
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
        inspector.dispatch(AnalysisInspectorCommand::ChannelState {
            layer_id,
            source_index: index,
            state: next,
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
                    inspector.dispatch(AnalysisInspectorCommand::ChannelWindow {
                        layer_id,
                        source_index: index,
                        window: value,
                    });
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
    let pane_id = controller.pane_id();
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
        origin: session.identity.origin().get_untracked(),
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
        let _ = session.shell.layout_revision().get();
        Some((
            RawPlaneState {
                content: Rc::new(RawPlaneContent {
                    tab_id: crate::dataset_workspace::DatasetTabId {
                        authority: authority.clone(),
                        tab_generation: std::num::NonZeroU64::new(pane_generation.max(1))
                            .expect("analysis pane generation is nonzero"),
                    },
                    origin: session.identity.origin().get_untracked(),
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
                    timepoint: timepoint.get(),
                    batch_generation: pane_generation,
                    interaction_active: false,
                    render_stream: newvolim_protocol::RenderStreamId::analysis_pane(pane_id.0),
                    owner_token: Some(pane_owner.with_value(|owner| owner.token())),
                    cache: cache.clone(),
                    labels,
                    label_cache: label_cache.clone(),
                    source_plan_cache: source_plan_cache.clone(),
                }),
                focus: focus.get(),
                zoom: zoom.get(),
                slab: newvolim_protocol::PlaneSlab::default(),
            },
            cut.get(),
        ))
    });
    view! { <SlicePaneSurface plane=plane source=SlicePaneImageSource::Raw { pane_id, source }/> }
}

#[component]
fn ImagePaneCore(
    controller: PlanePaneController,
    inspector: AnalysisInspectorController,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let plane_workspace = PlaneGlWorkspace::new();
    provide_context(StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(
        plane_workspace.clone(),
    ));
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
    request_animation_frame(move || {
        layout_tick.update(|tick| *tick = tick.wrapping_add(1));
    });
    let viewport = move || -> Option<PlaneViewport> {
        let _ = layout_tick.get();
        let _ = session.shell.layout_revision().get();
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
    let navigation = StoredValue::new(SliceNavigationGesture::default());
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        navigation.update_value(|gesture| {
            gesture.begin(ev.pointer_id(), [ev.client_x(), ev.client_y()]);
        });
        if let Some(target) = ev
            .current_target()
            .and_then(|value| value.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        if !navigation.get_value().tracks(ev.pointer_id()) {
            return;
        }
        if ev.buttons() & 1 == 0 {
            navigation.update_value(|gesture| {
                gesture.cancel(ev.pointer_id());
            });
            return;
        }
        let client = [ev.client_x(), ev.client_y()];
        let previous = navigation
            .try_update_value(|gesture| gesture.replace_last(ev.pointer_id(), client))
            .flatten();
        if let (Some(current), Some(previous)) = (viewport(), previous) {
            inspector.dispatch(AnalysisInspectorCommand::Focus(current.focus_after_pan([
                f64::from(client[0] - previous[0]),
                f64::from(client[1] - previous[1]),
            ])));
        }
        ev.prevent_default();
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        inspector.dispatch(AnalysisInspectorCommand::Zoom(wheel_zoom(
            zoom.get_untracked(),
            ev.delta_y(),
            0.0015,
            0.05,
        )));
        ev.prevent_default();
    };
    let scale_bar = move || {
        let descriptor = descriptor.get_value();
        viewport()?.scale_bar(&descriptor.spatial_units_xyz)
    };
    view! {
        <div class="image-pane-core" data-pane-id=pane_id.0 node_ref=node_ref
            on:pointerdown=on_down on:pointermove=on_move
            on:pointerup=move |ev| { navigation.update_value(|gesture| { gesture.finish(ev.pointer_id()); }); }
            on:pointercancel=move |ev| { navigation.update_value(|gesture| { gesture.cancel(ev.pointer_id()); }); }
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default() on:wheel=on_wheel>
            <PlaneGlWorkspaceCanvas workspace=plane_workspace/>
            <AnalysisRawPlaneCanvas controller=image_controller/>
            <SlicePaneChrome
                plane=Plane::Xy
                capabilities=SlicePaneCapabilities::ANALYSIS
                scale_bar=Signal::derive(move || scale_bar())
                status=Signal::derive(move || if descriptor.get_value().voxel_shape_xyz[2] > 1 {
                    format!("XY · Z {}", cut.get())
                } else { "XY".to_owned() })
            />
        </div>
    }
}

pub(super) fn source_object_pane() -> impl IntoView {
    let session = expect_context::<Session>();
    let inspector = AnalysisInspectorController::new(
        session.analysis,
        session.identity,
        session.request_authority(),
        session.shell,
    );
    let descriptor = inspector.descriptor();
    let layers = inspector.layers();
    let windows = inspector.windows();
    let label_summaries = inspector.label_summaries();
    let label_preferences = inspector.label_preferences();
    let labels_loading = inspector.labels_loading();
    let labels_error = inspector.labels_error();
    let automatic_display = inspector.automatic_display();
    let display_epoch = inspector.display_epoch();
    let focus = inspector.focus();
    let zoom = inspector.zoom();
    let cut = inspector.cut();
    let timepoint = inspector.timepoint();
    let descriptor_error = inspector.descriptor_error();
    let pane_id = session.allocate_pane_id();
    on_cleanup(move || inspector.dispatch(AnalysisInspectorCommand::Retire));
    Effect::new(move |_| {
        let _ = session.analysis.selected_object.get();
        let _ = session.identity.origin().get();
        let _ = session.identity.catalog().get();
        inspector.dispatch(AnalysisInspectorCommand::Synchronize);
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
                    }).or_else(|| inspector.requested_key().and_then(|key| Some(crate::catalog::CatalogDatasetKey {
                        source_id: key.source_id,
                        dataset_id: newvolim_protocol::CanonicalDatasetId::new(key.dataset_id).ok()?,
                    })));
                let open_dataset_disabled = open_dataset.clone();
                let open_dataset_click = open_dataset;
                let open_authority = inspector
                    .requested_key()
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
                        <button class="plain-button" on:click=move |_| inspector.dispatch(AnalysisInspectorCommand::FitSelected)>"Fit object"</button>
                        <button class="plain-button" class:active=move || automatic_display.get()
                            aria-pressed=move || automatic_display.get().to_string()
                            title="Use each source image's own channel colors and contrast"
                            on:click=move |_| {
                                let enabled = !automatic_display.get_untracked();
                                inspector.dispatch(AnalysisInspectorCommand::AutomaticDisplay(enabled));
                            }>"Auto color"</button>
                        <Show when=move || SlicePaneCapabilities::ANALYSIS.plane_controls
                            && descriptor.get().is_some_and(|image| image.voxel_shape_xyz[2] > 1)>
                            <button class="plain-button" on:click=move |_| inspector.dispatch(AnalysisInspectorCommand::Cut(cut.get_untracked().saturating_sub(1)))>"− Z"</button>
                            <input type="range" aria-label="Z plane" min="0" max=move || descriptor.get().map(|image| image.voxel_shape_xyz[2].saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || cut.get().to_string() on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { inspector.dispatch(AnalysisInspectorCommand::Cut(value)); }/>
                            <button class="plain-button" on:click=move |_| if let Some(image) = descriptor.get_untracked() {
                                inspector.dispatch(AnalysisInspectorCommand::Cut(cut.get_untracked().saturating_add(1).min(image.voxel_shape_xyz[2].saturating_sub(1))));
                            }>"Z +"</button>
                            <span>{move || format!("Z {}", cut.get())}</span>
                        </Show>
                        <Show when=move || SlicePaneCapabilities::ANALYSIS.time_controls
                            && descriptor.get().is_some_and(|image| image.timepoint_count > 1)>
                            <span>"T"</span>
                            <input type="range" aria-label="Timepoint" min="0"
                                max=move || descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || timepoint.get().to_string()
                                on:input=move |ev| {
                                    let parsed: Result<u32, _> = event_target_value(&ev).parse();
                                    if let (Ok(value), Some(image)) = (parsed, descriptor.get_untracked()) {
                                        inspector.dispatch(AnalysisInspectorCommand::Timepoint(value.min(image.timepoint_count.saturating_sub(1))));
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
                                            inspector.dispatch(AnalysisInspectorCommand::Retry);
                                        }>"Retry"</button>
                                    </div>
                                }.into_any()
                            } else {
                                view! { <><span class="busy">"●"</span>" Loading source image…"</> }.into_any()
                            }}
                        </div>
                    }>
                        {move || descriptor.get().map(|descriptor| view! {
                            <ImagePaneCore inspector=inspector controller={PlanePaneController::new(
                                pane_id,
                                Plane::Xy,
                                ImageViewState::new(
                                    descriptor,
                                    inspector
                                        .requested_key()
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
                            children=move |(_, layer, channel)| view! { <AnalysisChannelRow layer_id=layer channel=channel inspector=inspector windows=windows/> }/>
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
                                                on:change=move |ev| inspector.dispatch(AnalysisInspectorCommand::LabelVisible {
                                                    name: visible_write.clone(), visible: event_target_checked(&ev)
                                                })/>
                                            <span>{name}</span>
                                        </label>
                                        <label class="slider-row"><span>"Opacity"</span>
                                            <input type="range" min="0" max="100"
                                                prop:value=move || (label_preferences.get().get(&opacity_read).copied().unwrap_or_default().opacity * 100.0).round().to_string()
                                                on:input=move |ev| {
                                                    if let Ok(value) = event_target_value(&ev).parse::<f64>() {
                                                        inspector.dispatch(AnalysisInspectorCommand::LabelOpacity {
                                                            name: opacity_write.clone(), opacity: value / 100.0
                                                        });
                                                    }
                                                }/>
                                        </label>
                                        <label><input type="checkbox"
                                            prop:checked=move || label_preferences.get().get(&outline_read).copied().unwrap_or_default().outline
                                            on:change=move |ev| inspector.dispatch(AnalysisInspectorCommand::LabelOutline {
                                                name: outline_write.clone(), outline: event_target_checked(&ev)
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
                                let url = collection_object_crop_url(&session.identity.origin().get_untracked(), &gallery_collection_id.get_value(), collection_created_at_ms, &object, &point.source_revision, 256, [0.0, 1.0], false);
                                view! { <button title=label on:click=move |_| session.analysis_actions.select_analysis_point(point.clone(), false)><img src=url alt="Selected object crop"/></button> }
                            }/></div>
                        </div>
                    </Show>
                })
            }}
        </Show>
    }
}
