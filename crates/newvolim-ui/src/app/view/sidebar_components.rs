//! Dataset sidebar views.
use super::channel_components::ChannelRow;
use super::metadata_components::ImageMetadataEditor;
use super::surface_controls::SurfaceControls;
use crate::app::application::session::Session;
use crate::app::core::browser_error::js_error;
use crate::app::core::job_support::{job_state_name, BUILD_PYRAMID_DEFINITION};
use crate::app::features::annotations::instance_annotations::AnnotationSourceControl;
use crate::app::features::annotations::instance_overlays::InstanceOverlaysControl;
use crate::app::features::annotations::placement::PlacementControls;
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
use super::sidebar_saved_views::{BookmarkControls, MovieControls};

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
            <BookmarkControls/>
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
    let metadata_dataset = (!dataset.is_empty()).then_some(dataset.clone());
    view! {
        <div class="feature-card image-layer-card">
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
                <details class="card-menu layer-info-menu">
                    <summary aria-label="Image layer information" title="Image layer information">"…"</summary>
                    <div class="card-menu-popover layer-info-popover">
                        {metadata_dataset.clone().map(|_| view! { <button class="plain-button" on:click=move |_| metadata_open.set(true)>"Edit metadata…"</button> })}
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
                <PlacementControls layer=layer.clone()/>
                {layer.deformation.is_some().then(|| view! {
                    <crate::app::features::deformation::DeformationControls layer=layer.clone()/>
                })}
                <InstanceOverlaysControl instance_id=layer.instance_id.clone()/>
                <For each=move || layer.channels.clone() key=|channel| channel.source_index children=move |channel| {
                    view! { <ChannelRow layer_id=layer_id channel=channel/> }
                }/>
                <div class="row image-instance-actions">
                    <button class="plain-button" disabled=!can_move_up title="Composite earlier"
                        on:click=move |_| session.move_image_layer(layer_id, -1)>"↑"</button>
                    <button class="plain-button" disabled=!can_move_down title="Composite later"
                        on:click=move |_| session.move_image_layer(layer_id, 1)>"↓"</button>
                    <Show when=move || layer_id != 0>
                        <button class="plain-button danger-button" on:click=move |_| {
                            if window().confirm_with_message("Remove this image from the current view?").unwrap_or(false) {
                                session.remove_image_layer(layer_id);
                            }
                        }>"Remove"</button>
                    </Show>
                </div>
            </div>
            {metadata_dataset.map(|dataset| view! { <ImageMetadataEditor dataset=dataset open=metadata_open/> })}
        </div>
    }
}
