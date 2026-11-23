use super::channel_components::ChannelRow;
use super::metadata_components::ImageMetadataEditor;
use super::sidebar_feature_cards::CardMenu;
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
use leptos::task::spawn_local;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    AnnotationLayerKind, ExportPopulation, LandmarkPosition, LayerChannelSummary, MovieEasing,
    MovieOutputFormat, MovieTrack, ReviewOperation,
};
use newvolim_scene::authoring;
use newvolim_scene::authoring::AnnotationRole;
use wasm_bindgen::prelude::*;

#[component]
pub(super) fn AnnotationControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    let import_text = RwSignal::new(String::new());
    let roi_choice = RwSignal::new(String::new());
    let active = move || {
        session.editor_layers(false).into_iter().find(|layer| {
            layer.kind == AnnotationLayerKind::Annotation
                && Some(layer.id) == session.editor_target(false).layer
        })
    };
    let selected = move || {
        active().and_then(|layer| {
            layer
                .annotations
                .into_iter()
                .find(|item| Some(item.id) == session.editor_target(false).selected)
        })
    };
    view! {
        <div class="annotation-editor-panel" on:pointerdown=move |_|{session.activate_annotation_editor(false);} on:focusin=move |_|{session.activate_annotation_editor(false);}>
        <div class="card-header section-card-header">
            <button class="card-disclosure" aria-label="Show or hide annotation settings" aria-expanded=move||expanded.get().to_string() on:click=move|_|expanded.update(|value| *value = !*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
            <h3>"Annotations"</h3>
            <button class="plain-button compact-button" aria-label="Add 3D box" disabled=move||session.readonly()||session.editor_target(false).layer.is_none()
                title="Create a dataset-bound box at the current focus; edit its corners in any pane" on:click=move |_|session.create_box_annotation()>"+ 3D box"</button>
            <Show when=move||session.resources.annotations().loading.get()>
                <span class="layer-meta busy">{move||session.resources.annotations().loading_count.get().map(|count|format!("drawing {count}…")).unwrap_or_else(||"loading…".into())}</span>
            </Show>
            <button class="plain-button compact-button" on:click=move |_| {
                if let Ok(Some(name)) = window().prompt_with_message_and_default("Name for the new annotation layer", "manual") {
                    let name = name.trim();
                    if !name.is_empty() { session.create_annotation_layer(name.to_string()); }
                }
            }>"New layer"</button>
            <Show when=move||session.editor_target(false).layer.is_some()>
                <CardMenu on_delete=Callback::new(move |_|session.remove_annotation_layer())/>
            </Show>
        </div>
        <Show when=move||expanded.get()>
        <AnnotationSourceControl landmarks=false/>
        <Show when=move || !session.resources.annotations().roi_tables.get().is_empty()>
            <div class="row">
                <select aria-label="Stored ROI table" on:change=move |ev| roi_choice.set(event_target_value(&ev))>
                    <option value="">"ROI table…"</option>
                    {move || session.resources.annotations().roi_tables.get().into_iter().map(|table| view! {
                        <option value=table.name.clone() disabled=!table.supported>{format!("{} ({})", table.name, table.backend)}</option>
                    }).collect_view()}
                </select>
                <button class="plain-button" disabled=move || roi_choice.get().is_empty()
                    on:click=move |_| session.import_annotation_roi(roi_choice.get_untracked())>"Import"</button>
            </div>
        </Show>
        <Show when=move || session.editor_layers(false).iter().any(|layer| layer.kind == AnnotationLayerKind::Annotation)>
            <div class="row">
                <select aria-label="Active annotation layer" on:change=move |ev| {
                    session.annotations.select_layer(event_target_value(&ev).parse().ok());
                }>
                    {move || session.editor_layers(false).into_iter().filter(|layer| layer.kind == AnnotationLayerKind::Annotation).map(|layer| view! {
                        <option value=layer.id.to_string() prop:selected=move || session.editor_target(false).layer == Some(layer.id)>{layer.name}</option>
                    }).collect_view()}
                </select>
            </div>
            <div class="row">
                <input type="text" class="annotation-name" aria-label="Annotation save target"
                    title="Within this dataset: annotations/<name> preserves all geometry; tables/<name> writes ROI boxes"
                    prop:value=move || active().map(|layer| layer.save_target).unwrap_or_default()
                    on:input=move |ev| {
                        let target = event_target_value(&ev);
                        if let Some(layer) = session.resources.annotations().layer.get_untracked() {
                            session.resources.annotations().change_layer_save_target(layer, target);
                        }
                    } />
                <button class="plain-button" on:click=move |_| session.save_annotations()>"Save"</button>
            </div>
            <label class="hint"><input type="checkbox" prop:checked=move || active().is_some_and(|layer| layer.visible)
                on:change=move |ev| session.set_annotation_visibility(event_target_checked(&ev)) />" Show layer"</label>
            <div class="hint">{move || active().map(|layer| format!("{} shapes{}", layer.annotations.len(), if layer.dirty { " • unsaved" } else { "" })).unwrap_or_default()}</div>
            <div class="row">
                <label>"Class" <input type="text" aria-label="Class for new annotations" prop:value=move || session.editor_style(false).class
                    on:input=move |ev| session.resources.annotations().select_class(event_target_value(&ev)) /></label>
            </div>
            <div class="row">
                <label>"Type" <select aria-label="Object type for new annotations" on:change=move |ev| session.resources.annotations().select_object_type(AnnotationRole::parse(&event_target_value(&ev)))>
                    <option value="annotation">"annotation"</option><option value="detection">"detection"</option>
                    <option value="cell">"cell"</option><option value="tile">"tile"</option><option value="tmaCore">"TMA core"</option>
                </select></label>
                <label><input type="checkbox" prop:checked=move || session.editor_style(false).filled
                    on:change=move |ev| session.resources.annotations().change_fill(event_target_checked(&ev)) />" Fill"</label>
                <label><input type="checkbox" prop:checked=move || session.editor_style(false).color_by_class
                    on:change=move |ev| session.resources.annotations().change_color_by_class(event_target_checked(&ev)) />" Color by class"</label>
            </div>
            <div class="row">
                <label>"Opacity" <input type="number" min="0" max="1" step="0.05" aria-label="Annotation opacity"
                    prop:value=move || session.editor_style(false).opacity.to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.resources.annotations().change_opacity(value.clamp(0.0, 1.0)); } } /></label>
                <label>"Point size" <input type="number" min="2" max="40" step="1" aria-label="Annotation point size"
                    prop:value=move || session.editor_style(false).point_size.to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.resources.annotations().change_point_size(value.clamp(2.0, 40.0)); } } /></label>
                <label>"Z slab" <input type="number" min="0" max="64" step="1" aria-label="Annotation Z slab"
                    prop:value=move || session.editor_style(false).slab.to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.resources.annotations().change_slab(value.clamp(0.0, 64.0)); } } /></label>
            </div>
            <div class="row">
                <label>"Layer color" <input type="color" aria-label="Annotation layer color" prop:value=move || color_hex(session.editor_style(false).class_color)
                    on:input=move |ev| if let Some(color) = parse_color_hex(&event_target_value(&ev)) { session.resources.annotations().change_class_color(color); } /></label>
                <label><input type="checkbox" prop:checked=move || session.editor_style(false).dense_region
                    on:change=move |ev| session.resources.annotations().change_dense_region(event_target_checked(&ev)) />" Dense region"</label>
            </div>
            <div class="row">
                <label>"Line width" <input type="number" min="0" step="0.5" aria-label="Width for new lines"
                    placeholder="geometric" prop:value=move || session.editor_style(false).stroke_width.map(|value| value.to_string()).unwrap_or_default()
                    on:change=move |ev| session.resources.annotations().change_stroke_width(event_target_value(&ev).parse::<f64>().ok().filter(|value| *value > 0.0)) /></label>
            </div>
            <div class="row">
                <label><input type="checkbox" prop:checked=move || session.editor_style(false).world_radius
                    on:change=move |ev| session.resources.annotations().change_world_radius_mode(event_target_checked(&ev)) />" World radius"</label>
                <input type="number" min="0.1" step="1" aria-label="Point radius in world pixels" disabled=move || !session.editor_style(false).world_radius
                    prop:value=move || {
                        let class = session.editor_style(false).class;
                        session.editor_style(false).class_radii.get(&class).copied().unwrap_or(session.editor_style(false).radius).to_string()
                    }
                    on:change=move |ev| { if let Ok(radius) = event_target_value(&ev).parse::<f64>() {
                        let radius = radius.clamp(0.1, 10000.0);
                        let class = session.resources.annotations().class.get_untracked();
                        if class.is_empty() { session.resources.annotations().change_radius(radius); }
                        else { session.resources.annotations().change_class_radius(class, radius); }
                    } } />
            </div>
            <div class="row">
                <label>"Show class" <select aria-label="Filter annotation class" on:change=move |ev| {
                    let value = event_target_value(&ev);
                    session.resources.annotations().change_filter((value != "__all__").then_some(value));
                }>
                    <option value="__all__">"all"</option>
                    {move || {
                        let mut classes = active().map(|layer| layer.annotations.into_iter().map(|item| item.label).collect::<Vec<_>>()).unwrap_or_default();
                        classes.sort(); classes.dedup();
                        classes.into_iter().map(|class| {
                            let label = if class.is_empty() { "unclassified".to_string() } else { class.clone() };
                            view! { <option value=class>{label}</option> }
                        }).collect_view()
                    }}
                </select></label>
            </div>
            <div class="annotation-list">
                {move || active().map(|layer| authoring::in_tree_order(&layer.annotations).into_iter().take(200).map(|(item, depth)| {
                    let id = item.id;
                    let children = layer.annotations.iter().filter(|candidate| candidate.parent == Some(id)).count();
                    let label = format!("#{} {}{}{}{}", id, item.display_name(),
                        if children > 0 { format!(" ({children} inside)") } else { String::new() },
                        if item.dense_region { " ▨ dense" } else { "" }, if item.locked { " 🔒" } else { "" });
                    view! { <button class="annotation-row" class:active=move || session.editor_target(false).selected == Some(id)
                        style:padding-left=format!("{}px", 8 + depth * 12)
                        on:click=move |_| { session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id))); session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::Select)); }>{label}</button> }
                }).collect_view()).unwrap_or_default()}
            </div>
            <Show when=move || selected().is_some()>
                <div class="annotation-edit">
                    <div class="hint">{move || selected().and_then(|item| match item.semantic {
                        Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) => Some(format!(
                            "Graph: {} nodes · {} edges · {}. Radii: {}. Line width is a display style.",
                            graph.nodes.len(), graph.edges.len(), if graph.directed { "directed" } else { "undirected" },
                            graph.radius_unit.as_deref().unwrap_or("unknown"))),
                        _ => None,
                    }).unwrap_or_default()}</div>
                    <Show when=move || selected().is_some_and(|item| matches!(item.semantic, Some(newvolim_protocol::AnnotationSemantic::Graph(_))))>
                        <label><input type="checkbox" aria-label="Show graph nodes"
                            prop:checked=move || selected().is_some_and(|item| matches!(item.semantic, Some(newvolim_protocol::AnnotationSemantic::Graph(g)) if g.show_nodes))
                            on:change=move |ev| { let show=event_target_checked(&ev);session.edit_selected_annotation(|item| {
                                if let Some(newvolim_protocol::AnnotationSemantic::Graph(g))=item.semantic.as_mut(){g.show_nodes=show;}
                            }); }/>" Show graph nodes"</label>
                        <label><input type="checkbox" aria-label="Show graph through volume"
                            prop:checked=move || selected().is_some_and(|item| matches!(item.semantic, Some(newvolim_protocol::AnnotationSemantic::Graph(g)) if g.show_through_volume))
                            on:change=move |ev| { let show=event_target_checked(&ev);session.edit_selected_annotation(|item| {
                                if let Some(newvolim_protocol::AnnotationSemantic::Graph(g))=item.semantic.as_mut(){g.show_through_volume=show;}
                            }); }/>" Show through volume"</label>
                    </Show>
                    <label>"Name" <input type="text" aria-label="Selected annotation name" prop:value=move || selected().and_then(|item| item.name).unwrap_or_default()
                        on:change=move |ev| { let name = event_target_value(&ev); session.edit_selected_annotation(|item| item.name = (!name.is_empty()).then_some(name)); } /></label>
                    <label>"Class" <input type="text" aria-label="Selected annotation class" prop:value=move || selected().map(|item| item.label).unwrap_or_default()
                        on:change=move |ev| { let class = event_target_value(&ev); session.edit_selected_annotation(|item| item.label = class); } /></label>
                    <label><input type="checkbox" prop:checked=move || selected().is_some_and(|item| item.locked)
                        on:change=move |ev| { let locked = event_target_checked(&ev); session.edit_selected_annotation(|item| item.locked = locked); } />" Locked"</label>
                    <label>"Object type" <select aria-label="Selected object type" prop:value=move || selected().map(|item| item.object_type.as_str()).unwrap_or("annotation")
                        on:change=move |ev| { let kind = AnnotationRole::parse(&event_target_value(&ev)); session.edit_selected_annotation(|item| item.object_type = kind); }>
                        <option value="annotation">"annotation"</option><option value="detection">"detection"</option>
                        <option value="cell">"cell"</option><option value="tile">"tile"</option><option value="tmaCore">"TMA core"</option>
                    </select></label>
                    <label>"Color" <input type="color" aria-label="Selected annotation color" prop:value=move || color_hex(selected().and_then(|item| item.color).unwrap_or([255, 216, 72]))
                        on:change=move |ev| { if let Some(color) = parse_color_hex(&event_target_value(&ev)) { session.edit_selected_annotation(|item| item.color = Some(color)); } } /></label>
                    <label>"Stroke width" <input type="number" min="0" step="0.5" aria-label="Selected stroke width" placeholder="geometric" disabled=move || selected().is_some_and(|item| item.semantic.is_some())
                        prop:value=move || selected().and_then(|item| item.stroke_width).map(|value| value.to_string()).unwrap_or_default()
                        on:change=move |ev| { let width = event_target_value(&ev).parse::<f64>().ok().filter(|value| *value > 0.0); session.edit_selected_annotation(|item| item.stroke_width = width); } /></label>
                    <super::box_annotations::BoxBoundsEditor/>
                    <label>"Z start" <input type="number" min="0" step="1" aria-label="Selected Z plane" disabled=move||selected().is_some_and(|a|matches!(a.semantic,Some(newvolim_protocol::AnnotationSemantic::Box3d(_)))) prop:value=move || selected().map(|item| item.plane.z.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(z) = event_target_value(&ev).parse::<i32>() { session.edit_selected_annotation(|item| item.plane.z = z.max(0)); } } /></label>
                    <label>"Z span" <input type="number" min="0" step="1" aria-label="Selected Z extent" disabled=move||selected().is_some_and(|a|matches!(a.semantic,Some(newvolim_protocol::AnnotationSemantic::Box3d(_)))) prop:value=move || selected().map(|item| item.z_extent.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(span) = event_target_value(&ev).parse::<u32>() { session.edit_selected_annotation(|item| item.z_extent = span); } } /></label>
                    <label>"T span" <input type="number" min="0" step="1" aria-label="Selected time extent" disabled=move||selected().is_some_and(|a|matches!(a.semantic,Some(newvolim_protocol::AnnotationSemantic::Box3d(_)))) prop:value=move || selected().map(|item| item.t_extent.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(span) = event_target_value(&ev).parse::<u32>() { session.edit_selected_annotation(|item| item.t_extent = span); } } /></label>
                    <label><input type="checkbox" disabled=move || selected().is_some_and(|item| item.semantic.is_some()) prop:checked=move || selected().is_some_and(|item| item.dense_region)
                        on:change=move |ev| { let dense = event_target_checked(&ev); session.edit_selected_annotation(|item| item.dense_region = dense); } />" Dense region"</label>
                    <div class="row">
                        <button class="plain-button" on:click=move |_| if let Some(id) = session.resources.annotations().selected.get_untracked() { session.annotation_action(format!("{id}/detach")); }>"Detach"</button>
                        <button class="plain-button" on:click=move |_| if let Some(id) = session.resources.annotations().selected.get_untracked() { session.delete_annotation(id); }>"Delete"</button>
                    </div>
                </div>
            </Show>
            <div class="row">
                <button class="plain-button" on:click=move |_| session.annotation_action("renest".into())>"Renest"</button>
                <a class="plain-button" href=move || {
                    let (Some(dataset), Some(layer)) = (session.annotation_dataset_id(), session.editor_target(false).layer) else { return "#".into() };
                    format!("{}/geojson", annotation_layer_url(&session.identity.origin().get(), &dataset, layer))
                } download="annotations.geojson">"Export GeoJSON"</a>
            </div>
            <button class="plain-button" title="Save physical bounding boxes in an ngio CSV ROI table. Non-box shapes are flattened and counted in the status line."
                on:click=move |_| session.save_annotation_roi()>"Export ROI table (boxes)"</button>
            <details>
                <summary>"Import GeoJSON"</summary>
                <input type="file" accept=".geojson,application/geo+json,application/json" aria-label="Choose GeoJSON file"
                    on:change=move |ev| {
                        let file = ev.target().and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
                            .and_then(|input| input.files()).and_then(|files| files.get(0));
                        if let Some(file) = file {
                            spawn_local(async move {
                                match wasm_bindgen_futures::JsFuture::from(file.text()).await {
                                    Ok(value) => if let Some(text) = value.as_string() { import_text.set(text); },
                                    Err(error) => session.fail(format!("read GeoJSON file: {}", js_error(error))),
                                }
                            });
                        }
                    } />
                <textarea aria-label="GeoJSON to import" prop:value=move || import_text.get() on:input=move |ev| import_text.set(event_target_value(&ev))></textarea>
                <button class="plain-button" disabled=move || import_text.get().is_empty()
                    on:click=move |_| session.import_annotations(import_text.get_untracked())>"Replace layer"</button>
            </details>
        </Show>
        </Show>
        </div>
    }
}
