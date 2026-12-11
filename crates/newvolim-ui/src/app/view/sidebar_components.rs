//! Dataset sidebar views.
use super::channel_components::ChannelRow;
use super::metadata_components::ImageMetadataEditor;
use super::surface_controls::SurfaceControls;
use crate::app::application::session::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::job_support::{job_state_name, BUILD_PYRAMID_DEFINITION};
use crate::app::features::annotations::instance_annotations::AnnotationSourceControl;
use crate::app::features::annotations::instance_overlays::InstanceOverlaysControl;
use crate::app::features::measurements::object_ui_state::selected_object_id;
#[cfg(feature = "ui-overlay-tracking")]
use crate::app::features::tracking::view::TrackingControls;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::{label3d_mode_control, FeatureCommand, LayerId};
use crate::app::view::image_group_controls::ImageGroupControls;
use crate::label_presentation::Label3dMode;
use crate::label_presentation::MergePick;
use crate::measurement_gate::ObjectDisplayMode;
use crate::overlay_colors::{color_hex, parse_color_hex};
use crate::tracking_state::is_identity_column;
use crate::transport::annotations::annotation_layer_url;
use crate::transport::views::movie_keyframe_thumbnail_url;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use crate::ui_capabilities::{compiled, OverlayCapability, UiCapability};
use crate::workspace_route::{show_share_link, WorkspacePage};
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    AnnotationLayerKind, ExportPopulation, LandmarkPosition, LayerChannelSummary, MovieEasing,
    MovieOutputFormat, MovieTrack, ReviewOperation,
};
use newvolim_scene::authoring;
use newvolim_scene::authoring::AnnotationRole;
use wasm_bindgen::prelude::*;

use super::sidebar_annotations::AnnotationControls;
use super::sidebar_feature_cards::{
    CardMenu, FeatureControls, LabelCardMenu, LandmarkControls, LayerCardShell, ObjectCardMenu,
    SamObjectControls,
};
use super::sidebar_saved_views::MovieControls;

#[component]
pub(in crate::app) fn Sidebar() -> impl IntoView {
    let session = expect_context::<Session>();
    let add_choice = RwSignal::new(String::new());
    #[cfg(feature = "ui-overlay-tracking")]
    let tracking_controls = view! {
        <Show when=move || compiled(UiCapability::Overlay(OverlayCapability::Tracking))>
            <TrackingControls/>
        </Show>
    };
    #[cfg(not(feature = "ui-overlay-tracking"))]
    let tracking_controls = ();
    view! {
        <aside class="control-panel" class:hidden=move || !session.shell.panel_open_projection().get()>
            <div class="layer-block layer-block-first">
                <h3>"Layers"</h3>
                <Show when=move || session.resources.workspace().layers.get().is_empty()>
                    <div class="hint">"No image layers yet."</div>
                </Show>
                <ImageGroupControls/>
                <div class="row add-image-instance">
                    <select aria-label="Dataset to superimpose" on:change=move |ev| add_choice.set(event_target_value(&ev))>
                        <option value="">"Add image…"</option>
                        {move || session.identity.dataset_locators().get().into_iter().map(|name| { let value = name.clone(); view! { <option value=value>{name}</option> } }).collect_view()}
                    </select>
                    <button class="accent-button" disabled=move || add_choice.get().is_empty()
                        title="Superimpose this dataset in the shared 2D and 3D views"
                        on:click=move |_| session.add_layer(add_choice.get())>"Add"</button>
                </div>
            </div>
            <Show when=move || compiled(UiCapability::Overlay(OverlayCapability::Movies))><MovieControls/></Show>
            <FeatureControls/>
            <Show when=move || compiled(UiCapability::Overlay(OverlayCapability::SamObjects))><SamObjectControls/></Show>
            {tracking_controls}
            <Show when=move || compiled(UiCapability::Overlay(OverlayCapability::Landmarks))><div class="layer-block add-layer">
                <LandmarkControls/>
            </div></Show>
            <Show when=move || compiled(UiCapability::Overlay(OverlayCapability::Annotations))><div class="layer-block add-layer">
                <AnnotationControls/>
            </div></Show>
            <SurfaceControls/>
        </aside>
    }
}

#[component]
pub(in crate::app) fn BuildPyramidAction(dataset: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let dataset = StoredValue::new(dataset);
    let available = move || {
        session
            .job_store
            .domain()
            .definitions()
            .get()
            .iter()
            .any(|definition| definition.id == BUILD_PYRAMID_DEFINITION)
    };
    view! {
        <Show when=available>
            {move || {
                let target = dataset.get_value();
                let job = session.job_store.presentation().pyramid().get().filter(|job| job.dataset == target);
                let has_levels = session.resources.workspace().layers
                    .get()
                    .first()
                    .and_then(|layer| layer.storage.clone())
                    .is_some_and(|storage| storage.pyramid);
                match job {
                    Some(job) if job.id.is_empty() || !job.state.terminal() => {
                        let id = job.id.clone();
                        let percent = job
                            .percent
                            .map(|value| format!(" {:.0}%", value * 100.0))
                            .unwrap_or_default();
                        view! {
                            <div class="build-pyramid busy-state" on:pointerdown=|ev: web_sys::PointerEvent| ev.stop_propagation()>
                                <span class="busy">"●"</span>
                                <span>{format!("Building pyramid ({}){percent} · {}", job_state_name(job.state), job.message)}</span>
                                <Show when={let id = id.clone(); move || !id.is_empty()}>
                                    <button class="plain-button" on:click={
                                        let id = id.clone();
                                        move |_| {
                                            session.route.apply(crate::app::core::route_store::RouteCommand::PageOpened(WorkspacePage::Jobs));
                                            session.select_job(id.clone());
                                        }
                                    }>"Show job"</button>
                                </Show>
                            </div>
                        }
                        .into_any()
                    }
                    other => {
                        let failure = other.map(|job| {
                            format!("Pyramid build {}: {}", job_state_name(job.state), job.message)
                        });
                        let hint = if has_levels {
                            "Adds coarser levels with page-sized, unsharded chunks after the existing ones, in the background. The existing levels stay as they are, so 3D uses only the new coarser levels; full-resolution 3D still needs the store rechunked."
                        } else {
                            "Writes coarser levels with page-sized, unsharded chunks into this dataset, in the background. Existing data is not changed; the view reloads when the job finishes."
                        };
                        view! {
                            <div class="build-pyramid" on:pointerdown=|ev: web_sys::PointerEvent| ev.stop_propagation()>
                                {failure.map(|failure| view! { <div class="error">{failure}</div> })}
                                <button class="accent-button" title=hint on:click=move |_| session.build_pyramid_job(dataset.get_value())>
                                    {if has_levels { "Add pyramid levels" } else { "Build pyramid" }}
                                </button>
                                <span class="hint">{hint}</span>
                            </div>
                        }
                        .into_any()
                    }
                }
            }}
        </Show>
    }
}

#[component]
pub(in crate::app) fn LayerCard(
    layer: LayerChannelSummary,
    can_move_up: bool,
    can_move_down: bool,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let layer_id = layer.layer_id;
    let dataset = layer.dataset_id.clone();
    let display_name = if layer.name.trim().is_empty() {
        dataset.clone()
    } else {
        layer.name.clone()
    };
    let source_path = layer.source_path.clone();
    let source_revision = layer.source_revision.clone();
    let instance_id = layer.instance_id.clone();
    let count = layer.channels.len();
    let storage = layer.storage.clone();
    let storage_info = storage.clone();
    // Hidden reference layers (for example a metadata-only comparison grid) must not lead with
    // meaningless fill-value contrast controls. They remain available and can be expanded, while
    // the visible image sources open normally.
    let expanded = move || {
        session
            .resources
            .presentation()
            .layer_card_expanded()
            .get()
            .get(&layer_id)
            .copied()
            .unwrap_or(layer.visible)
    };
    let metadata_open = RwSignal::new(false);
    // The layer list is one more view of the unified selection: clicking a card selects its
    // layer (Shift or Ctrl/Cmd adds or removes), exactly like clicking its tissue in a pane.
    let editor = use_context::<crate::app::features::deformation::DeformationEditor>();
    let select_instance = StoredValue::new(instance_id.clone());
    let selection = use_context::<crate::app::features::selection::Selection>();
    let selected = move || {
        selection.is_some_and(|selection| selection.pose().is_selected(&select_instance.get_value()))
    };
    let pick_instance = StoredValue::new(instance_id.clone());
    let pick_excluded = move || {
        session
            .resources
            .placement()
            .pick_excluded()
            .with(|excluded| excluded.contains(&pick_instance.get_value()))
    };
    let metadata_dataset = (!dataset.is_empty()).then_some(dataset.clone());
    view! {
        <div class="feature-card image-layer-card" class:selected-layer=selected
            aria-current=move || selected().then_some("true")
            on:click=move |ev: web_sys::MouseEvent| {
                // Clicks on the card's own controls (checkboxes, sliders, menus) do not select.
                use wasm_bindgen::JsCast;
                let on_control = ev
                    .target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                    .and_then(|element| element.closest("input, select, button, details, a, textarea, label").ok().flatten())
                    .is_some();
                let Some(selection) = selection else { return };
                if on_control {
                    return;
                }
                let picked = crate::app::features::selection::Picked::Layer {
                    instance: select_instance.get_value(),
                    name: String::new(),
                };
                let toggle = ev.shift_key() || ev.ctrl_key() || ev.meta_key();
                if toggle || !selected() {
                    selection.apply(picked, toggle);
                }
            }>
            <div class="card-header">
                <button class="card-disclosure" aria-label="Show or hide image layer settings"
                    aria-expanded=move || expanded().to_string()
                    on:click=move |_| { let next=!expanded(); session.resources.presentation().apply(crate::app::services::presentation_store::PresentationCommand::LayerCardDisclosure { id: layer_id, expanded: next }); }>
                    {move || if expanded() { "▼" } else { "▶" }}
                </button>
                <label class="card-title" title=format!("{}\n{}\n{}", display_name, source_path, source_revision)>
                    <input type="checkbox" prop:checked=layer.visible
                        on:change=move |ev| session.set_layer_visible(layer_id, event_target_checked(&ev))/>
                    {display_name.clone()}
                </label>
                {(!layer.visible).then(|| view! { <span class="layer-meta">"hidden"</span> })}
                {layer.deformation.is_some().then(|| view! { <span class="layer-meta" title="This image carries a B-spline displacement field (edit it in the Deform tab)">"B-spline"</span> })}
                <details class="card-menu layer-info-menu">
                    <summary aria-label="Image layer actions and information" title="Image layer actions and information">"…"</summary>
                    <div class="card-menu-popover layer-info-popover">
                        <button class="plain-button" title="Centre all 2D views and the 3D view on this image"
                            on:click=move |ev| { close_card_menu(&ev); crate::app::features::layer_pose::go_to_layer(session, layer_id); }>"Go to"</button>
                        <button class="plain-button" disabled=!can_move_up title="Composite this image before the one above it"
                            on:click=move |ev| { close_card_menu(&ev); session.move_image_layer(layer_id, -1); }>"Draw earlier (below)"</button>
                        <button class="plain-button" disabled=!can_move_down title="Composite this image after the one below it"
                            on:click=move |ev| { close_card_menu(&ev); session.move_image_layer(layer_id, 1); }>"Draw later (on top)"</button>
                        <label class="card-menu-check" title="Right-click picking in 2D and 3D ignores this image">
                            <input type="checkbox" prop:checked=pick_excluded
                                on:change=move |ev| session.resources.placement().apply(
                                    crate::app::services::placement_store::PlacementCommand::PickExclusionChanged {
                                        instance_id: pick_instance.get_value(),
                                        excluded: event_target_checked(&ev),
                                    })/>
                            "Exclude from picking"
                        </label>
                        <Show when=move || layer_id != 0>
                            <button class="plain-button danger-button" on:click=move |ev| {
                                close_card_menu(&ev);
                                if window().confirm_with_message("Remove this image from the current view?").unwrap_or(false) {
                                    session.remove_image_layer(layer_id);
                                }
                            }>"Remove from view"</button>
                        </Show>
                        {editor.map(|editor| view! {
                            <button class="plain-button" title="Select this image and edit its position and deformation in the Deform ribbon tab"
                                on:click=move |ev| {
                                    close_card_menu(&ev);
                                    if let Some(selection) = selection {
                                        selection.apply(crate::app::features::selection::Picked::Layer { instance: select_instance.get_value(), name: String::new() }, false);
                                    }
                                    editor.set_target(Some(select_instance.get_value()));
                                    editor.request_open();
                                }>"Open Deform tab"</button>
                        })}
                        <hr/>
                        {metadata_dataset.clone().map(|_| view! { <button class="plain-button" on:click=move |ev| { close_card_menu(&ev); metadata_open.set(true); }>"Edit metadata…"</button> })}
                        <strong>{instance_id.clone()}</strong>
                        <div title=source_path.clone()>{source_path.clone()}</div>
                        <div title=source_revision.clone()>{source_revision.clone()}</div>
                        <strong>{format!("{count} channels")}</strong>
                        {storage_info.map(|storage| view! {
                            <div>{storage.summary()}</div>
                            <div>{format!("level 0 {}×{}×{}", storage.level0_shape_zyx[0], storage.level0_shape_zyx[1], storage.level0_shape_zyx[2])}</div>
                            <div>{format!("coarsest {}×{}×{} (z×y×x)", storage.coarsest_shape_zyx[0], storage.coarsest_shape_zyx[1], storage.coarsest_shape_zyx[2])}</div>
                            <div>{format!("finest usable 3D level: {}", storage.finest_3d_level.map(|level| level.to_string()).unwrap_or_else(|| "none".into()))}</div>
                        })}
                    </div>
                </details>
            </div>
            {storage.as_ref().map(|storage| {
                let problems = [storage.three_d_error.clone(), storage.two_d_error.clone()];
                view! {
                    {problems.iter().flatten().map(|problem| view! { <div class="error storage-problem">{problem.clone()}</div> }).collect_view()}
                    {(!dataset.is_empty() && problems.iter().any(Option::is_some))
                        .then(|| dataset.clone())
                        .map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                    {storage.three_d_warning.clone().map(|warning| view! { <div class="hint storage-problem">{warning}</div> })}
                }
            })}
            <div class="card-content image-layer-content" class:hidden=move || !expanded()>
                <InstanceOverlaysControl instance_id=layer.instance_id.clone()/>
                {
                    let channels = layer.channels.clone();
                    let rows = move || view! {
                        <For each=move || channels.clone() key=|channel| channel.source_index children=move |channel| {
                            view! { <ChannelRow layer_id=layer_id channel=channel/> }
                        }/>
                    };
                    // Long channel lists start collapsed so many-image views stay scannable.
                    if count > LONG_CHANNEL_LIST {
                        view! { <details class="layer-channels"><summary>{format!("{count} channels")}</summary>{rows()}</details> }.into_any()
                    } else {
                        rows().into_any()
                    }
                }
            </div>
            {metadata_dataset.map(|dataset| view! { <ImageMetadataEditor dataset=dataset open=metadata_open/> })}
        </div>
    }
}

/// Close the `<details>` card menu that contains the clicked control.
fn close_card_menu(event: &web_sys::MouseEvent) {
    use wasm_bindgen::JsCast;
    if let Some(menu) = event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        .and_then(|element| element.closest("details").ok().flatten())
    {
        let _ = menu.remove_attribute("open");
    }
}

/// Image layers with more channels than this start with their channel list collapsed.
const LONG_CHANNEL_LIST: usize = 4;
