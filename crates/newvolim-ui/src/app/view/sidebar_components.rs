//! Dataset sidebar views.
use super::channel_components::ChannelRow;
use super::metadata_components::ImageMetadataEditor;
use super::surface_controls::SurfaceControls;
use crate::api::OrthogonalPlane as Plane;
use crate::api::{
    annotation_layer_url, color_hex, movie_keyframe_thumbnail_url, parse_color_hex,
    AnnotationLayerKind, ExportPopulation, LandmarkPosition, LayerChannelSummary, MovieEasing,
    MovieOutputFormat, MovieTrack, ReviewOperation,
};
use crate::app::application::session::Session;
use crate::app::core::image_group::ImageGroupControls;
use crate::app::core::job_support::{job_state_name, BUILD_PYRAMID_DEFINITION};
use crate::app::features::annotations::instance_annotations::AnnotationSourceControl;
use crate::app::features::annotations::instance_overlays::InstanceOverlaysControl;
use crate::app::features::annotations::placement::PlacementControls;
use crate::app::features::measurements::object_ui_state::selected_object_id;
#[cfg(feature = "ui-overlay-tracking")]
use crate::app::features::tracking::view::TrackingControls;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::feature_store::{
    label3d_mode_control, FeatureCommand, Label3dMode, LayerId,
};
use crate::app::services::http_client::js_error;
use crate::label_presentation::MergePick;
use crate::measurement_gate::ObjectDisplayMode;
use crate::tracking_state::is_identity_column;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use crate::ui_capabilities::{compiled, OverlayCapability, UiCapability};
use crate::workspace_route::{show_share_link, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::qupath;
use newvolim_scene::qupath::ObjectType;
use wasm_bindgen::prelude::*;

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
        <aside class="control-panel" class:hidden=move || !session.panel_open.get()>
            <div class="layer-block layer-block-first">
                <h3>"Layers"</h3>
                <Show when=move || session.resources.workspace().layers.get().is_empty()>
                    <div class="hint">"No image layers yet."</div>
                </Show>
                <ImageGroupControls/>
                <div class="row add-image-instance">
                    <select aria-label="Dataset to superimpose" on:change=move |ev| add_choice.set(event_target_value(&ev))>
                        <option value="">"Add image…"</option>
                        {move || session.dataset_locators.get().into_iter().map(|name| { let value = name.clone(); view! { <option value=value>{name}</option> } }).collect_view()}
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
fn BookmarkControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    view! {
        <div class="layer-block bookmark-controls">
            <div class="card-header section-card-header">
                <button class="card-disclosure" aria-label="Show or hide bookmarks" aria-expanded=move||expanded.get().to_string()
                    on:click=move |_|expanded.update(|value| *value = !*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
                <h3>"Bookmarks"</h3>
                <button class="plain-button compact-button" title="Create a link to the current view" on:click=move |_|session.share_current_view()>"Share"</button>
                <button class="plain-button compact-button" on:click=move |_|{
                    if let Ok(Some(name))=window().prompt_with_message_and_default("Bookmark name","View") {
                        let name=name.trim(); if !name.is_empty(){session.create_bookmark(name.into())}
                    }
                }>"Save"</button>
            </div>
            <Show when=move||expanded.get()>
                <Show when=move||!session.resources.presentation().bookmarks().get().is_empty() fallback=||view!{<div class="hint">"No saved views."</div>}>
                    <div class="movie-list">
                        {move||session.resources.presentation().bookmarks().get().into_iter().map(|bookmark|{
                            let open_id=bookmark.id.clone(); let update_enabled_id=bookmark.id.clone(); let update_id=bookmark.id.clone(); let share_id=bookmark.id.clone(); let delete_id=bookmark.id.clone(); let selected_id=bookmark.id.clone();
                            view!{<div class="movie-list-row" class:selected=move||session.resources.presentation().active_bookmark().get().is_some_and(|v|v.id==selected_id)>
                                <button class="plain-button movie-open" on:click=move |_|session.open_bookmark(open_id.clone())><span>{bookmark.name}</span></button>
                                <button class="icon-button" title="Replace with current view" disabled=move||!session.resources.presentation().active_bookmark().get().is_some_and(|v|v.id==update_enabled_id) on:click=move |_|session.update_bookmark_from_current(update_id.clone())>"↻"</button>
                                <button class="icon-button" title="Create shared link" on:click=move |_|session.share_bookmark(share_id.clone())>"↗"</button>
                                <button class="icon-button" title="Delete bookmark" on:click=move |_|if window().confirm_with_message("Delete this bookmark?").unwrap_or(false){session.delete_bookmark(delete_id.clone())}>"×"</button>
                            </div>}
                        }).collect_view()}
                    </div>
                </Show>
                <Show when=move||!session.resources.presentation().shared_views().get().is_empty()>
                    <div class="hint">"Shared links"</div>
                    <div class="movie-list">{move||session.resources.presentation().shared_views().get().into_iter().map(|share|{
                        let show_token=share.token.clone(); let revoke_token=share.token.clone(); let label=share.source_bookmark_id.as_deref().and_then(|id|session.resources.presentation().bookmarks().get_untracked().into_iter().find(|bookmark|bookmark.id==id).map(|bookmark|bookmark.name)).unwrap_or_else(||"Current view".into());
                        view!{<div class="movie-list-row">
                            <button class="plain-button movie-open" title="Show link" on:click=move |_|show_share_link(&format!("/?sharedView={show_token}"))><span>{label}</span><small>{share.token.chars().take(12).collect::<String>()}</small></button>
                            <button class="icon-button" title="Revoke shared link" on:click=move |_|if window().confirm_with_message("Revoke this shared link?").unwrap_or(false){session.revoke_shared_view(revoke_token.clone())}>"×"</button>
                        </div>}
                    }).collect_view()}</div>
                </Show>
            </Show>
        </div>
    }
}

#[component]
fn MovieControls(#[prop(optional)] initially_expanded: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(initially_expanded);
    let template = RwSignal::new("turntable".to_owned());
    let property_track = RwSignal::new("orientation".to_owned());
    let dragged_keyframe = RwSignal::new(None::<String>);
    view! {
        <div class="layer-block movie-controls">
            <div class="card-header section-card-header">
                <button class="card-disclosure" aria-label="Show or hide movies" aria-expanded=move||expanded.get().to_string()
                    on:click=move |_| expanded.update(|value| *value = !*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
                <h3>"Movies"</h3>
                <button class="plain-button compact-button" on:click=move |_| {
                    if let Ok(Some(name)) = window().prompt_with_message_and_default("Movie name", "Turntable") {
                        let name = name.trim();
                        if !name.is_empty() { session.create_movie(name.to_owned()); }
                    }
                }>"New"</button>
            </div>
            <Show when=move||expanded.get()>
                <Show when=move||!session.resources.presentation().movies().get().is_empty() fallback=||view!{<div class="hint">"No saved movies."</div>}>
                    <div class="movie-list">
                        {move||session.resources.presentation().movies().get().into_iter().map(|movie|{let id=movie.id.clone();let delete_id=movie.id.clone();let selected_id=movie.id.clone();view!{
                            <div class="movie-list-row" class:selected=move||session.resources.presentation().movie().get().is_some_and(|active|active.id==selected_id)>
                                <button class="plain-button movie-open" on:click=move |_|session.open_movie(id.clone())>
                                    <span>{movie.name}</span><small>{format!("{} keyframes · {:.1}s",movie.keyframe_count,movie.duration_seconds)}</small>
                                </button>
                                <button class="icon-button" title="Delete movie" aria-label="Delete movie" on:click=move |_|{
                                    if window().confirm_with_message("Delete this movie project?").unwrap_or(false){session.delete_movie(delete_id.clone())}
                                }>"×"</button>
                            </div>
                        }}).collect_view()}
                    </div>
                </Show>
                {move||session.resources.presentation().movie().get().map(|project|{
                    let duration=project.duration_seconds;
                    let movie_id=project.id.clone();
                    let movie_revision=project.revision;
                    let movie_origin=session.origin.get_untracked();
                    let movie_dataset=project.dataset_id.clone();
                    let overlays=project.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();
                    view!{
                        <div class="movie-editor">
                            <div class="row movie-actions">
                                <button class="accent-button" on:click=move |_|session.add_movie_keyframe()>"Add keyframe"</button>
                                <button class="plain-button" on:click=move |_|if session.resources.presentation().movie_playing().get_untracked(){session.stop_movie_preview()}else{session.preview_movie()}>{move||if session.resources.presentation().movie_playing().get(){"Stop"}else{"Preview"}}</button>
                            </div>
                            <div class="row movie-template">
                                <select aria-label="Movie template" on:change=move|ev|template.set(event_target_value(&ev))>
                                    <option value="turntable">"360° turntable"</option>
                                    <option value="rock">"Rocking rotation"</option>
                                    <option value="views">"First to last view"</option>
                                    <option value="time">"Timepoint sweep"</option>
                                    <option value="x-slice">"X slice sweep"</option>
                                    <option value="y-slice">"Y slice sweep"</option>
                                    <option value="z-slice">"Z slice sweep"</option>
                                    <option value="hold">"Pause / hold"</option>
                                    <option value="round-trip">"Round trip"</option>
                                </select>
                                <button class="plain-button" on:click=move |_|session.apply_movie_template(&template.get_untracked())>"Apply template"</button>
                            </div>
                            <input class="movie-scrubber" aria-label="Movie time" type="range" min="0" max=duration.to_string() step="0.01"
                                prop:value=move||session.resources.presentation().movie_time().get().to_string()
                                on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.stop_movie_preview();session.seek_movie(value)}/>
                            <div class="movie-time">{move||format!("{:.2} / {:.2} s",session.resources.presentation().movie_time().get(),duration)}</div>
                            <div class="movie-storyboard">
                                {project.scene_keyframes.iter().cloned().enumerate().map(|(index,keyframe)|{
                                    let seek=keyframe.at_seconds;
                                    let replace_id=keyframe.id.clone();
                                    let duplicate_id=keyframe.id.clone();
                                    let delete_id=keyframe.id.clone();
                                    let drag_id=keyframe.id.clone();
                                    let drop_id=keyframe.id.clone();
                                    let transition_id=keyframe.id.clone();
                                    let easing_id=keyframe.id.clone();
                                    let thumbnail=movie_keyframe_thumbnail_url(&movie_origin,&movie_dataset,&movie_id,&keyframe.id,movie_revision);
                                    let transition_duration=project.scene_keyframes.get(index+1).map(|next|next.at_seconds-keyframe.at_seconds);
                                    let current_easing=keyframe.easing_to_next;
                                    view!{
                                    <div class="movie-keyframe" draggable="true"
                                        on:dragstart=move |_|dragged_keyframe.set(Some(drag_id.clone()))
                                        on:dragover=move |event|event.prevent_default()
                                        on:drop=move |event|{event.prevent_default();if let Some(from)=dragged_keyframe.get_untracked(){session.reorder_movie_keyframe(from,drop_id.clone())}dragged_keyframe.set(None)}>
                                        <button class="movie-keyframe-preview" title="Show this keyframe" on:click=move |_|session.seek_movie(seek)>
                                            <img src=thumbnail alt=format!("Keyframe {}",index+1) loading="lazy"/>
                                            <span>{index+1}</span><small>{format!("{seek:.1}s")}</small>
                                        </button>
                                        <div class="movie-keyframe-actions">
                                            <button title="Replace with current view" on:click=move |_|session.replace_movie_keyframe(replace_id.clone())>"↻"</button>
                                            <button title="Duplicate keyframe" on:click=move |_|session.duplicate_movie_keyframe(duplicate_id.clone())>"⧉"</button>
                                            <button title="Delete keyframe" on:click=move |_|session.delete_movie_keyframe(delete_id.clone())>"×"</button>
                                        </div>
                                        {transition_duration.map(|seconds|view!{
                                            <div class="movie-transition" title="Transition to the next keyframe">
                                                <label>"Next"<input aria-label="Transition duration in seconds" type="number" min="0" step="0.1" prop:value=format!("{seconds:.2}")
                                                    on:change=move|event|if let Ok(value)=event_target_value(&event).parse(){session.set_movie_transition(transition_id.clone(),value,current_easing)}/></label>
                                                <select aria-label="Transition easing" on:change=move|event|{
                                                    let easing=match event_target_value(&event).as_str(){"linear"=>MovieEasing::Linear,"hold"=>MovieEasing::Hold,_=>MovieEasing::Smooth};
                                                    session.set_movie_transition(easing_id.clone(),seconds,easing)
                                                }>
                                                    <option value="smooth" prop:selected=current_easing==MovieEasing::Smooth>"Smooth"</option>
                                                    <option value="linear" prop:selected=current_easing==MovieEasing::Linear>"Linear"</option>
                                                    <option value="hold" prop:selected=current_easing==MovieEasing::Hold>"Hold"</option>
                                                </select>
                                            </div>
                                        })}
                                    </div>
                                }}).collect_view()}
                            </div>
                            <details class="movie-track-editor">
                                <summary>{format!("Property tracks ({})",project.tracks.len())}</summary>
                                <div class="row">
                                    <select aria-label="Property track" on:change=move|event|property_track.set(event_target_value(&event))>
                                        <option value="orientation">"Camera orientation"</option>
                                        <option value="focus">"Camera focus"</option>
                                        <option value="zoom">"Camera zoom"</option>
                                        <option value="time">"Dataset time"</option>
                                        <option value="depth">"Ray depth"</option>
                                        <option value="slice-x">"X slice"</option>
                                        <option value="slice-y">"Y slice"</option>
                                        <option value="slice-z">"Z slice"</option>
                                    </select>
                                    <button class="plain-button" on:click=move |_|session.add_movie_property_track(&property_track.get_untracked())>"Add"</button>
                                </div>
                                <div class="movie-track-list">
                                    {project.tracks.iter().enumerate().map(|(index,track)|view!{
                                        <div><span>{movie_track_label(track)}</span><button title="Remove property track" on:click=move |_|session.remove_movie_track(index)>"×"</button></div>
                                    }).collect_view()}
                                </div>
                            </details>
                            <div class="movie-overlay-settings">
                                <label><input type="checkbox" prop:checked=overlays.scale_bar on:change=move|event|{
                                    if let Some(movie)=session.resources.presentation().movie().get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(event_target_checked(&event),current.timestamp,current.title)}
                                }/>" Scale bar"</label>
                                <label><input type="checkbox" prop:checked=overlays.timestamp on:change=move|event|{
                                    if let Some(movie)=session.resources.presentation().movie().get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(current.scale_bar,event_target_checked(&event),current.title)}
                                }/>" Time"</label>
                                <label class="movie-title">"Title"<input type="text" placeholder="none" prop:value=overlays.title.unwrap_or_default() on:change=move|event|{
                                    if let Some(movie)=session.resources.presentation().movie().get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(current.scale_bar,current.timestamp,Some(event_target_value(&event)))}
                                }/></label>
                            </div>
                            <div class="movie-export-settings">
                                <label>"Width" <input type="number" min="16" max="8192" prop:value=project.default_render.width.to_string()
                                    on:change=move|ev|if let Ok(width)=event_target_value(&ev).parse(){if let Some(movie)=session.resources.presentation().movie().get_untracked(){session.update_movie_render_settings(width,movie.default_render.height,movie.default_render.frames_per_second,movie.default_render.format)}}/></label>
                                <label>"Height" <input type="number" min="16" max="8192" prop:value=project.default_render.height.to_string()
                                    on:change=move|ev|if let Ok(height)=event_target_value(&ev).parse(){if let Some(movie)=session.resources.presentation().movie().get_untracked(){session.update_movie_render_settings(movie.default_render.width,height,movie.default_render.frames_per_second,movie.default_render.format)}}/></label>
                                <label>"FPS" <input type="number" min="1" max="240" prop:value=project.default_render.frames_per_second.to_string()
                                    on:change=move|ev|if let Ok(fps)=event_target_value(&ev).parse(){if let Some(movie)=session.resources.presentation().movie().get_untracked(){session.update_movie_render_settings(movie.default_render.width,movie.default_render.height,fps,movie.default_render.format)}}/></label>
                                <label>"Format" <select on:change=move|ev|{let format=match event_target_value(&ev).as_str(){"webm"=>MovieOutputFormat::WebmVp9,"frames"=>MovieOutputFormat::PngSequence,_=>MovieOutputFormat::Mp4H264};if let Some(movie)=session.resources.presentation().movie().get_untracked(){session.update_movie_render_settings(movie.default_render.width,movie.default_render.height,movie.default_render.frames_per_second,format)}}>
                                    <option value="mp4" prop:selected=project.default_render.format==MovieOutputFormat::Mp4H264>"MP4 / H.264"</option>
                                    <option value="webm" prop:selected=project.default_render.format==MovieOutputFormat::WebmVp9>"WebM / VP9"</option>
                                    <option value="frames" prop:selected=project.default_render.format==MovieOutputFormat::PngSequence>"PNG sequence"</option>
                                </select></label>
                            </div>
                            <button class="accent-button movie-render" on:click=move |_|session.render_movie()>"Render in background"</button>
                        </div>
                    }
                })}
            </Show>
        </div>
    }
}

fn movie_track_label(track: &MovieTrack) -> String {
    match track {
        MovieTrack::CameraOrientation { .. } => "Camera orientation".into(),
        MovieTrack::CameraFocus { .. } => "Camera focus".into(),
        MovieTrack::CameraZoom { .. } => "Camera zoom".into(),
        MovieTrack::Timepoint { .. } => "Dataset time".into(),
        MovieTrack::SlicePosition { axis, .. } => format!(
            "{} slice",
            ["X", "Y", "Z"].get(*axis as usize).unwrap_or(&"?")
        ),
        MovieTrack::DepthScale { .. } => "Ray depth".into(),
        MovieTrack::ChannelEnabled { channel_key, .. } => {
            format!("Channel {channel_key} visibility")
        }
        MovieTrack::ChannelColor { channel_key, .. } => format!("Channel {channel_key} colour"),
        MovieTrack::ChannelWindow { channel_key, .. } => format!("Channel {channel_key} window"),
        MovieTrack::ChannelOpacity { channel_key, .. } => format!("Channel {channel_key} opacity"),
        MovieTrack::ChannelInverted { channel_key, .. } => {
            format!("Channel {channel_key} inversion")
        }
        MovieTrack::LayerOpacity { layer_key, .. } => format!("Layer {layer_key} opacity"),
        MovieTrack::LayerVisibility { layer_key, .. } => format!("Layer {layer_key} visibility"),
    }
}

#[component]
pub(in crate::app) fn MoviePane() -> impl IntoView {
    view! {
        <section class="pane movie-pane">
            <MovieControls initially_expanded=true/>
        </section>
    }
}

#[component]
fn CardMenu(on_delete: Callback<()>) -> impl IntoView {
    view! {
        <details class="card-menu">
            <summary aria-label="Layer actions" title="Layer actions">"…"</summary>
            <div class="card-menu-popover">
                <button title="Remove this block from the current viewer session" on:click=move |_| on_delete.run(())>"Delete"</button>
            </div>
        </details>
    }
}

#[component]
fn LabelCardMenu(name: String, has_color_table: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <details class="card-menu">
            <summary aria-label="Label actions and information" title="Label actions and information">"…"</summary>
            <div class="card-menu-popover object-card-menu">
                <Show when=move || has_color_table>
                    <span>"Color source"</span>
                    <div class="object-menu-status" title="This label image provides an OME-Zarr image-label color table. ROZT uses those stored colors for label IDs.">
                        "Image-label colors"
                    </div>
                    <hr/>
                </Show>
                <button title="Remove this block from the current viewer session"
                    on:click=move |_| session.trash_segmentation(name.clone())>"Delete"</button>
            </div>
        </details>
    }
}

#[component]
fn ObjectCardMenu(name: String, table_status: String, view_status: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let export_all = name.clone();
    let export_toggled = name.clone();
    let export_gated = name.clone();
    let export_deleted = name.clone();
    let delete_name = name;
    view! {
        <details class="card-menu">
            <summary aria-label="Object actions" title="Object actions">"…"</summary>
            <div class="card-menu-popover object-card-menu">
                <span>"Status"</span>
                <div class="object-menu-status">{table_status}</div>
                <div class="object-menu-status">{view_status}</div>
                <hr/>
                <span>"Export"</span>
                <button on:click=move |_| session.export_objects(export_all.clone(), ExportPopulation::All)>"All objects"</button>
                <button on:click=move |_| session.export_objects(export_toggled.clone(), ExportPopulation::Toggled)>"Included objects"</button>
                <button on:click=move |_| session.export_objects(export_gated.clone(), ExportPopulation::Gated)>"Current gate"</button>
                <button on:click=move |_| session.export_objects(export_deleted.clone(), ExportPopulation::Deleted)>"Deleted objects"</button>
                <hr/>
                <button on:click=move |_| session.trash_segmentation(delete_name.clone())>"Delete result"</button>
            </div>
        </details>
    }
}

fn flatten_object_value(prefix: &str, value: &serde_json::Value, rows: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(values) => {
            for (name, value) in values {
                let name = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_object_value(&name, value, rows);
            }
        }
        serde_json::Value::Null => rows.push((prefix.to_owned(), "—".into())),
        serde_json::Value::String(value) => rows.push((prefix.to_owned(), value.clone())),
        other => rows.push((prefix.to_owned(), other.to_string())),
    }
}

#[component]
fn ObjectInspectionTable(value: serde_json::Value) -> impl IntoView {
    let mut rows = Vec::new();
    flatten_object_value("", &value, &mut rows);
    view! {
        <table class="object-inspection">
            <tbody>{rows.into_iter().map(|(name, value)| view! { <tr><th>{name}</th><td>{value}</td></tr> }).collect_view()}</tbody>
        </table>
    }
}

/// Shared controlled shell for every sidebar layer card. The owner supplies the
/// disclosure state; the shell deliberately owns no local signal that can reset
/// when discovery or polling replaces a row.
#[component]
fn LayerCardShell(
    expanded: Signal<bool>,
    on_toggle: Callback<()>,
    disclosure_label: &'static str,
    #[prop(optional, into)] class: String,
    header: Children,
    children: Children,
) -> impl IntoView {
    let class = format!("feature-card {class}");
    view! {
        <div class=class>
            <div class="card-header">
                <button class="card-disclosure" aria-label=disclosure_label
                    aria-expanded=move || expanded.get().to_string()
                    on:click=move |_| on_toggle.run(())>
                    {move || if expanded.get() { "▼" } else { "▶" }}
                </button>
                {header()}
            </div>
            <div class="card-content" class:hidden=move || !expanded.get()>{children()}</div>
        </div>
    }
}

/// Persistent SAM data belongs with the other annotation data in the sidebar. The ribbon only
/// contains actions that operate on the image.
#[component]
fn SamObjectControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="layer-block sam-object-controls">
            <h3>"SAM objects"</h3>
            <div class="sam-object-settings">
                <label class="compact-control">"Model"
                    <select aria-label="Segmentation model" title="Immutable model revision used for preview and acceptance"
                        disabled=move || session.resources.segmentation().models().get().is_empty()
                        on:change=move |ev| {
                            let revision = event_target_value(&ev);
                            session.resources.segmentation().apply(crate::app::SegmentationCommand::ModelSelected((!revision.is_empty()).then_some(revision)));
                            session.resources.segmentation().apply(crate::app::SegmentationCommand::PreviewChanged(None));
                            session.resources.segmentation().apply(crate::app::SegmentationCommand::CorrectionsLoaded(Vec::new()));
                            session.resources.segmentation().apply(crate::app::SegmentationCommand::CorrectionRedoLoaded(Vec::new()));
                            session.queue_sam_work_area_save();
                            session.dispatch_ui(crate::app::SessionUiCommand::StatusChanged("Segmentation model changed; run Preview again".into()));
                        }>
                        <Show when=move || !session.resources.segmentation().models().get().is_empty()
                            fallback=|| view! { <option value="">"Development predictor"</option> }>
                            {move || session.resources.segmentation().models().get().into_iter().filter(|model| !model.archived).map(|model| {
                                let revision = model.revision_id.clone();
                                let selected_revision = revision.clone();
                                let label = if model.deployment_aliases.is_empty() { model.display_name } else {
                                    format!("{} ({})", model.display_name, model.deployment_aliases.join(", "))
                                };
                                view! { <option value=revision prop:selected=move || session.resources.segmentation().model_revision_id().get().as_deref() == Some(selected_revision.as_str())>{label}</option> }
                            }).collect_view()}
                        </Show>
                    </select>
                </label>
                <div class="sam-type-list" aria-label="SAM annotation types">
                    <span class="sam-list-label">"Types"</span>
                    {move || session.resources.segmentation().label_schema().get().classes.into_iter()
                        .filter(|class| !class.disabled)
                        .map(|class| {
                            let class_id = class.class_id;
                            let color = class.color_rgba;
                            view! {
                                <button class="sam-type-row" class:active=move || session.resources.segmentation().active_class_id().get() == class_id
                                    title="Select this annotation type"
                                    on:click=move |_| session.set_sam_annotation_type(class_id)>
                                    <span class="sam-type-color" style:background-color=format!("rgba({},{},{},{})", color[0], color[1], color[2], f64::from(color[3])/255.0)></span>
                                    <span>{class.name}</span>
                                </button>
                            }
                        }).collect_view()}
                </div>
                <div class="row">
                    <button class="plain-button" on:click=move |_| session.new_sam_annotation_type()>"New type…"</button>
                    <button class="plain-button" on:click=move |_| session.rename_sam_annotation_type()>"Rename…"</button>
                    <button class="plain-button"
                        disabled=move || !session.resources.segmentation().work_areas().get().iter().any(|area| !area.published_results.is_empty())
                        title="Copy the saved labels, prompts, image settings, and type names into an immutable training set"
                        on:click=move |_| session.create_sam_training_snapshot()>"Create training set…"</button>
                </div>
            </div>
            <Show when=move || !session.resources.segmentation().work_areas().get().is_empty()
                fallback=|| view! { <div class="hint">"No work areas."</div> }>
                <For each=move || session.resources.segmentation().work_areas().get() key=|area|area.id.clone() children=move|area| {
                    let id = area.id.clone();
                    let disclosure_id = id.clone();
                    let select_id = id.clone();
                    let delete_id = id.clone();
                    let active = session.resources.segmentation().work_area().get().as_ref().is_some_and(|selected| selected.id == id);
                    let result_count = area.published_results.len();
                    let expanded = Signal::derive(move || session.resources.presentation().sam_card_expanded().get().get(&id).copied().unwrap_or(false));
                    view! {
                        <LayerCardShell class="sam-object-card" expanded=expanded
                            disclosure_label="Show or hide SAM objects"
                            on_toggle=Callback::new(move |_| {
                                let next = !session.resources.presentation().sam_card_expanded().get_untracked().get(&disclosure_id).copied().unwrap_or(false);
                                session.resources.presentation().apply(crate::app::PresentationCommand::SamCardDisclosure { id: disclosure_id.clone(), expanded: next });
                            })
                            header=Box::new(move || view! {
                                <button class="card-title sam-area-title" class:active=active
                                    title="Make this the active SAM work area"
                                    on:click=move |_| session.select_sam_work_area(Some(select_id.clone()))>{area.name.clone()}</button>
                                <span class="layer-meta">{format!("{result_count} saved labels")}</span>
                                <CardMenu on_delete=Callback::new(move |_| session.delete_sam_work_area_by_id(delete_id.clone()))/>
                            }.into_any())>
                                <div class="feature-inspection">{format!("{} · slice {} · {}×{} px", area.plane.label(), area.z, area.bounds[2]-area.bounds[0], area.bounds[3]-area.bounds[1])}</div>
                                <Show when=move || result_count == 0>
                                    <div class="hint">"No saved labels."</div>
                                </Show>
                                {area.published_results.into_iter().map(|result| {
                                    let class_name = result.annotation_class.as_ref().map(|class| class.name.as_str()).unwrap_or("untyped");
                                    view! { <div class="sam-published-object">
                                        <span>{format!("{} · ID {}", result.result_name, result.label_id)}</span>
                                        <span class="layer-meta">{format!("{} · {} px", class_name, result.foreground_voxels)}</span>
                                    </div> }
                                }).collect_view()}
                        </LayerCardShell>
                    }
                }/>
            </Show>
        </div>
    }
}

#[cfg(feature = "ui-label-identities")]
fn label_color_domains(
    metadata: Option<&ngff_label_map::IdentityGraphMetadata>,
) -> Vec<(ngff_label_map::DomainId, String)> {
    metadata
        .and_then(|metadata| {
            ngff_label_map::IdentityGraph::new(metadata.clone())
                .ok()
                .map(|graph| (metadata, graph))
        })
        .map(|(metadata, graph)| {
            metadata
                .domains
                .iter()
                .filter(|(domain, descriptor)| {
                    descriptor.role != "fragment"
                        && domain != &&metadata.default_display_domain
                        && graph.path(&metadata.default_display_domain, domain).is_ok()
                })
                .map(|(domain, descriptor)| (domain.clone(), descriptor.role.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(not(feature = "ui-label-identities"))]
fn label_color_domains(
    _: Option<&ngff_label_map::IdentityGraphMetadata>,
) -> Vec<(ngff_label_map::DomainId, String)> {
    Vec::new()
}

#[component]
fn FeatureControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Labels)) && !session.resources.features().label_layers().get().is_empty()>
            <div class="layer-block"><h3>"Labels" <Show when=move||session.resources.features().label_layers().get().iter().any(|label|label.selections().next().is_some())><button class="plain-button compact-button" title="Clear every label selection" on:click=move|_|session.clear_label_selection()>"Unselect"</button></Show></h3>
            <For each=move||session.resources.features().label_layers().get() key=|label|label.id().clone() children=move|label|{let name=label.summary.name.clone();let expand_name=name.clone();let expanded_id=LayerId::new(name.clone());let expanded=Signal::derive(move||session.resources.features().label_layers().get().iter().find(|candidate|candidate.id()==&expanded_id).is_some_and(|candidate|candidate.expanded));let title_name=name.clone();let label_visible=label.visible;let edit_name=name.clone();let opacity_name=name.clone();let color_name=name.clone();let outline_name=name.clone();let hover_outline_name=name.clone();let fragment_name=name.clone();let isolate_name=name.clone();let all_shape_name=name.clone();let all_shade_name=name.clone();let selected_color_mode_name=name.clone();let selected_color_name=name.clone();let shade_name=name.clone();let shape_name=name.clone();let toggled_name=name.clone();let restore_name=name.clone();let delete_name=name.clone();let merge_name=name.clone();let undo_name=name.clone();let segment_map=label.segment_map.clone();let can_edit_map=label.summary.has_segment_map||segment_map.as_ref().is_some_and(|map|map.present);let merge_pick=label.merge_pick;let selection_count=label.selections().count();let timepoints=label.summary.timepoints;let has_color_table=label.summary.has_color_table;let color_domains=label_color_domains(label.summary.identity_graph.as_ref());view!{
                <LayerCardShell expanded=expanded disclosure_label="Show or hide label settings"
                    on_toggle=Callback::new(move|_|session.dispatch_feature(FeatureCommand::ToggleExpanded{layer:LayerId::new(expand_name.clone())}))
                    header=Box::new(move||view!{
                        <label class="card-title" title=title_name.clone()><input type="checkbox" prop:checked=label_visible on:change=move|ev|session.dispatch_feature(FeatureCommand::SetVisible{layer:LayerId::new(edit_name.clone()),value:event_target_checked(&ev)})/>{title_name.clone()}</label>
                        {(timepoints>1).then(||{let count=timepoints;view!{<span class="layer-meta">{move||format!("frame {} of {count}",session.resources.workspace().timepoint.get().min(count-1)+1)}</span>}})}
                        {(selection_count>0).then(||view!{<span class="layer-meta">{format!("{selection_count} selected")}</span>})}
                        <LabelCardMenu name=delete_name has_color_table=has_color_table/>
                    }.into_any())>
                        <label class="compact-control">"Opacity" <input type="range" min="0" max="1" step="0.05" prop:value=label.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_feature(FeatureCommand::SetOpacity{layer:LayerId::new(opacity_name.clone()),value})}/></label>
                        {(!color_domains.is_empty()).then(||view!{<label class="compact-control">"Color by "<select disabled=move||session.resources.features().trail_settings().get().selected_only title="Track colours are kept while isolating the selected track or lineage" on:change=move|ev|{let value=event_target_value(&ev);let target=if value.is_empty(){None}else{ngff_label_map::DomainId::new(value).ok()};session.dispatch_feature(FeatureCommand::SetColorDomain{layer:LayerId::new(color_name.clone()),value:target});}><option value="" prop:selected=label.color_domain.is_none()>"Object ID"</option>{color_domains.into_iter().map(|(domain,role)|{let value=domain.as_str().to_owned();let selected=label.color_domain.as_ref()==Some(&domain);let title=match role.as_str(){"track"=>"Track ID","lineage"=>"Lineage","class"=>"Class",_=>role.as_str()}.to_owned();view!{<option value=value prop:selected=selected>{title}</option>}}).collect_view()}</select></label>})}
                        <div class="row"><label><input type="checkbox" prop:checked=label.outline on:change=move|ev|session.dispatch_feature(FeatureCommand::SetOutline{layer:LayerId::new(outline_name.clone()),value:event_target_checked(&ev)})/>" Outlines"</label><label title="Highlight only the boundary of the label under the mouse"><input type="checkbox" prop:checked=label.hover_outline on:change=move|ev|session.dispatch_feature(FeatureCommand::SetHoverOutline{layer:LayerId::new(hover_outline_name.clone()),value:event_target_checked(&ev)})/>" Hovered border"</label></div>
                        <div class="row label-visualization-controls">
                            <label title="Tint individual source fragments and show seams inside mapped objects"><input type="checkbox" disabled=!can_edit_map prop:checked=label.show_fragments on:change=move|ev|session.dispatch_feature(FeatureCommand::SetShowFragments{layer:LayerId::new(fragment_name.clone()),value:event_target_checked(&ev)})/>" Fragment structure"</label>
                            <label title="Show only the selected identity in this label layer"><input type="checkbox" prop:checked=label.isolate on:change=move|ev|session.dispatch_feature(FeatureCommand::SetIsolate{layer:LayerId::new(isolate_name.clone()),value:event_target_checked(&ev)})/>" Isolate"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Render every nonzero identity from this label layer in 3D">"All labels in 3D "<select prop:value=label3d_mode_control(label.all_3d) on:change=move|ev|session.dispatch_feature(FeatureCommand::SetAll3dMode{layer:LayerId::new(all_shape_name.clone()),value:Label3dMode::from_control(&event_target_value(&ev))})><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label title="Shade all labels using smoothed boundary normals"><input type="checkbox" disabled=!label.all_3d.visible() prop:checked=label.all_3d.shaded() on:change=move|ev|session.dispatch_feature(FeatureCommand::SetShadeAll3d{layer:LayerId::new(all_shade_name.clone()),value:event_target_checked(&ev)})/>" Shade all"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Choose how the selected identity from this label layer is rendered in 3D">"Selected in 3D "<select prop:value=label3d_mode_control(label.selected_3d) on:change=move|ev|session.dispatch_feature(FeatureCommand::SetSelected3dMode{layer:LayerId::new(shape_name.clone()),value:Label3dMode::from_control(&event_target_value(&ev))})><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label class="compact-control" title="Use each selected identity's categorical label color, or override it">"3D color "<select prop:value=if label.selected_3d_color.is_none(){"label"}else{"custom"} on:change=move|ev|session.dispatch_feature(FeatureCommand::SetSelected3dColor{layer:LayerId::new(selected_color_mode_name.clone()),value:(event_target_value(&ev)=="custom").then_some([0,229,255])})><option value="label">"Label color"</option><option value="custom">"Custom"</option></select></label>
                            {label.selected_3d_color.map(|custom|view!{<label title="Custom color for this label layer's selected labels in 3D"><input type="color" aria-label="Custom selected-label color" prop:value=color_hex(custom) on:input=move|ev|if let Some(color)=parse_color_hex(&event_target_value(&ev)){session.dispatch_feature(FeatureCommand::SetSelected3dColor{layer:LayerId::new(selected_color_name.clone()),value:Some(color)})}/></label>})}
                            <label title="Shade the selected label using smoothed boundary normals"><input type="checkbox" disabled=!label.selected_3d.visible() prop:checked=label.selected_3d.shaded() on:change=move|ev|session.dispatch_feature(FeatureCommand::SetShadeSelected3d{layer:LayerId::new(shade_name.clone()),value:event_target_checked(&ev)})/>" Shade label"</label>
                        </div>
                        <label><input type="checkbox" prop:checked=label.toggled_only on:change=move|ev|session.dispatch_feature(FeatureCommand::SetToggledOnly{layer:LayerId::new(toggled_name.clone()),value:event_target_checked(&ev)})/>" Included IDs only"</label>
                        {label.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_label_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div>})}
                        <div class="row proofread-controls">
                            <button class="plain-button" class:active=merge_pick.is_some() disabled=!can_edit_map title="Click a segment, then the segment to merge it with" on:click=move|_|session.dispatch_feature(FeatureCommand::SetMergePick{layer:LayerId::new(merge_name.clone()),value:if merge_pick.is_some(){None}else{Some(MergePick::First)}})>{match merge_pick{None=>"Merge…".to_owned(),Some(MergePick::First)=>"Merge: pick segment A".to_owned(),Some(MergePick::Second(a))=>format!("Merge {a} with: pick B")}}</button>
                            <button class="plain-button" title="Undo the latest segment map edit" disabled=!segment_map.as_ref().is_some_and(|m|m.can_undo) on:click=move|_|session.undo_segment_map(undo_name.clone())>"Undo merge"</button>
                            {segment_map.as_ref().filter(|m|m.present).map(|m|view!{<span class="layer-meta" title=format!("{} mapped fragments, stored in the {}",m.fragments,m.storage)>{format!("map rev {}",m.revision)}</span>})}
                        </div>
                </LayerCardShell>
            }}/></div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Measurements)) && !session.resources.measurements().measurement_tables().get().is_empty()>
            <div class="layer-block"><h3>"Measurement tables"</h3>
            <For each=move||session.resources.measurements().measurement_tables().get() key=|table|table.summary.name.clone() children=move|table|{let name=table.summary.name.clone();let expand_name=name.clone();let color_name=name.clone();let delete_name=name.clone();view!{
                <div class="feature-card"><div class="card-header">
                    <button class="card-disclosure" aria-label="Show or hide measurement settings" aria-expanded=table.expanded.to_string() on:click=move|_|session.dispatch_feature(FeatureCommand::ToggleMeasurementExpanded{table:expand_name.clone()})>{if table.expanded{"▼"}else{"▶"}}</button>
                    <span class="card-title">{name.clone()}</span><span class="layer-meta">{format!("{} rows{}",table.summary.count,table.summary.region.as_ref().map(|v|format!(" · {v}")).unwrap_or_default())}</span>
                    <CardMenu on_delete=Callback::new(move |_|session.dispatch_feature(FeatureCommand::DeleteMeasurementTable{table:delete_name.clone()}))/>
                </div>
                <div class="card-content" class:hidden=!table.expanded>
                <label class="compact-control">"Paint labels"<select on:change=move|ev|session.dispatch_feature(FeatureCommand::SetMeasurementColorBy{table:color_name.clone(),value:event_target_value(&ev).parse::<usize>().ok()})><option value="">"off"</option>{table.summary.columns.iter().enumerate().map(|(i,column)|view!{<option value=i.to_string() prop:selected=table.color_by==Some(i)>{column.name.clone()}</option>}).collect_view()}</select></label>
                {table.color_by.and_then(|column|table.summary.columns.get(column).and_then(|c|c.range).map(|full|(column,full))).map(|(_column,full)|{let range=table.filter.unwrap_or(full);let low=name.clone();let high=name.clone();view!{<div class="measurement-filter"><span>"visible"</span><input type="number" step="any" prop:value=range[0].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.dispatch_feature(FeatureCommand::SetMeasurementFilter{table:low.clone(),value:[value.min(range[1]),range[1]]});}}/><span>"–"</span><input type="number" step="any" prop:value=range[1].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.dispatch_feature(FeatureCommand::SetMeasurementFilter{table:high.clone(),value:[range[0],value.max(range[0])]});}}/></div>}})}
                </div>
                </div>
            }}/></div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Measurements)) && !session.resources.measurements().object_layers().get().is_empty()>
            <div class="layer-block"><h3>"Objects & measurements"</h3>
            <For each=move||session.resources.measurements().object_layers().get() key=|layer|layer.id().clone() children=move|layer|{let name=layer.summary.name.clone();let count_plane=session.resources.presentation().view_mode().get().single_plane().unwrap_or(Plane::Xy);let drawn=session.resources.measurements().object_drawn_counts().get()[count_plane.index()].get(&name).copied().unwrap_or(0);let table_status=match layer.summary.timepoints{Some(count)=>format!("{} rows · t {}/{}",layer.summary.count,session.resources.workspace().timepoint.get()+1,count),None=>format!("{} rows",layer.summary.count)};let view_status=if *layer.plane_too_dense.get(count_plane){format!("{} detections in view · zoom in to show them (limit 100,000)",layer.plane_totals.get(count_plane))}else if layer.visible&&*layer.plane_decimated.get(count_plane){format!("{drawn} drawn · showing a {} sample of {} in view · zoom in for all",layer.plane_points.get(count_plane).len(),layer.plane_totals.get(count_plane))}else if layer.visible&&drawn!=layer.plane_points.get(count_plane).len(){format!("{drawn} drawn · {} loaded",layer.plane_points.get(count_plane).len())}else if layer.visible{format!("{drawn} detections in view")}else{"Hidden".into()};let gated_count=session.resources.measurements().gate_editor().get().filter(|editor|editor.object_name==name).and_then(|editor|editor.response.map(|response|response.matching));let expand_name=name.clone();let expanded_id=LayerId::new(name.clone());let expanded=Signal::derive(move||session.resources.measurements().object_layers().get().iter().find(|candidate|candidate.id()==&expanded_id).is_some_and(|candidate|candidate.expanded));let header_name=name.clone();let menu_name=name.clone();let object_visible=layer.visible;let visible_name=name.clone();let color_name=name.clone();let size_name=name.clone();let opacity_name=name.clone();let slab_name=name.clone();let color_by_name=name.clone();let size_by_name=name.clone();let mode_name=name.clone();let gate_mode_name=name.clone();let restore_name=name.clone();let undo_name=name.clone();let isolate_3d_name=name.clone();let selected_id=selected_object_id(&layer);let tracking=session.resources.features().tracking().get();view!{
                <LayerCardShell expanded=expanded disclosure_label="Show or hide object settings"
                    on_toggle=Callback::new(move|_|session.dispatch_feature(FeatureCommand::ToggleObjectExpanded{layer:LayerId::new(expand_name.clone())}))
                    header=Box::new(move||view!{
                        <label class="card-title"><input type="checkbox" prop:checked=object_visible on:change=move|ev|session.dispatch_feature(FeatureCommand::SetObjectVisible{layer:LayerId::new(visible_name.clone()),value:event_target_checked(&ev)})/>{header_name.clone()}</label>
                        {selected_id.map(|id|view!{<span class="layer-meta selected-object-id">{format!("Selected: ID {id}")}</span>})}
                        <ObjectCardMenu name=menu_name table_status=table_status view_status=view_status/>
                    }.into_any())>
                    <div class="row"><label>"Color "<input type="color" prop:value=color_hex(layer.color) on:input=move|ev|if let Some(value)=parse_color_hex(&event_target_value(&ev)){session.dispatch_feature(FeatureCommand::SetObjectColor{layer:LayerId::new(color_name.clone()),value})}/></label></div>
                    <label class="compact-control">"Size"<input type="range" min="2" max="40" step="1" prop:value=layer.size.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_feature(FeatureCommand::SetObjectSize{layer:LayerId::new(size_name.clone()),value})}/></label>
                    <label class="compact-control">"Opacity"<input type="range" min="0" max="1" step="0.05" prop:value=layer.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_feature(FeatureCommand::SetObjectOpacity{layer:LayerId::new(opacity_name.clone()),value})}/></label>
                    <label class="compact-control">"Show"<select on:change=move|ev|{let value=match event_target_value(&ev).as_str(){"toggled"=>ObjectDisplayMode::Toggled,"gated"=>ObjectDisplayMode::Gated,_=>ObjectDisplayMode::All};session.dispatch_feature(FeatureCommand::SetObjectDisplayMode{layer:LayerId::new(mode_name.clone()),value})}><option value="all" prop:selected=layer.display_mode==ObjectDisplayMode::All>"all"</option><option value="toggled" prop:selected=layer.display_mode==ObjectDisplayMode::Toggled>"toggled"</option><option value="gated" disabled=move||session.resources.measurements().gate_editor().get().as_ref().is_none_or(|editor|editor.object_name!=gate_mode_name||editor.gate.all.is_empty()) prop:selected=layer.display_mode==ObjectDisplayMode::Gated>"gated"</option></select></label>
                    <label title="Render only the selected object from this table in the 3D view"><input type="checkbox" disabled=selected_id.is_none() prop:checked=layer.isolate_selected_3d on:change=move|ev|session.dispatch_feature(FeatureCommand::SetObjectIsolateSelected3d{layer:LayerId::new(isolate_3d_name.clone()),value:event_target_checked(&ev)})/><span>" Only selected in 3D"</span></label>
                    {layer.review.as_ref().map(|review|view!{<div class="feature-inspection">{format!("{} total · {} toggled{} · {} deleted",review.total,review.toggled,gated_count.map(|count|format!(" · {count} gated")).unwrap_or_default(),review.deleted)}</div>})}
                    {layer.review.as_ref().filter(|review|review.can_undo).map(|_|view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(undo_name.clone(),Vec::new(),ReviewOperation::Undo)>"Undo gate application"</button>})}
                    {layer.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<details><summary>{format!("Recently deleted ({})",review.recently_deleted.len())}</summary><div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div></details>})}
                    {layer.summary.has_z.then(||view!{<label class="compact-control">"Z slab"<input type="range" min="0" max="64" step="1" prop:value=layer.slab.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.dispatch_feature(FeatureCommand::SetObjectSlab{layer:LayerId::new(slab_name.clone()),value})}/></label>})}
                    {let categorical_name=name.clone();view!{<label title="Colour each value of the column by its own hashed colour (as label ids are) instead of on a ramp"><input type="checkbox" prop:checked=layer.categorical on:change=move|ev|session.dispatch_feature(FeatureCommand::SetObjectCategorical{layer:LayerId::new(categorical_name.clone()),value:event_target_checked(&ev)})/>" Categorical colours"</label>}}
                    <label class="compact-control">"Color by"<select on:change=move|ev|{let value:Option<usize>=event_target_value(&ev).parse().ok();let current=session.resources.measurements().object_layers().get_untracked().into_iter().find(|v|v.id().as_str()==color_by_name);if let Some(current)=current{let tracked=session.resources.features().tracking().get_untracked();let categorical=value.and_then(|i|current.summary.columns.get(i)).is_some_and(|column|is_identity_column(&column.name,&current.summary,&tracked));session.dispatch_feature(FeatureCommand::SetObjectColorBy{layer:LayerId::new(color_by_name.clone()),value,categorical})}}><option value="">"fixed"</option>{layer.summary.columns.iter().enumerate().filter(|(_,v)|v.numeric).map(|(i,v)|view!{<option value=i.to_string() prop:selected=layer.color_by==Some(i)>{v.name.clone()}</option>}).collect_view()}</select></label>
                    <label class="compact-control" title="3D marker size: a numeric voxel-count column draws each object as a sphere of that volume">"3D size by"<select on:change=move|ev|{let value=event_target_value(&ev).parse().ok();session.dispatch_feature(FeatureCommand::SetObjectSizeBy{layer:LayerId::new(size_by_name.clone()),value})}><option value="">"fixed (Size)"</option>{layer.summary.columns.iter().enumerate().filter(|(_,v)|v.numeric).map(|(i,v)|view!{<option value=i.to_string() prop:selected=layer.size_by==Some(i)>{v.name.clone()}</option>}).collect_view()}</select></label>
                    <details class="object-filter-menu"><summary>"Measurement filters"</summary><div>
                    {layer.summary.columns.iter().enumerate()
                        .filter(|(_,meta)|!is_identity_column(&meta.name,&layer.summary,&tracking))
                        .filter_map(|(column,meta)|meta.range.map(|range| {
                            let filter=layer.filters[column].unwrap_or(range);
                            let low_name=name.clone();
                            let high_name=name.clone();
                            view! {
                                <div class="measurement-filter">
                                    <span>{meta.name.clone()}</span>
                                    <input type="number" step="any" prop:value=filter[0].to_string()
                                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                                            session.dispatch_feature(FeatureCommand::SetObjectFilter { layer:LayerId::new(low_name.clone()), column, value:[value.min(filter[1]),filter[1]] });
                                        }}/>
                                    <span>"–"</span>
                                    <input type="number" step="any" prop:value=filter[1].to_string()
                                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                                            session.dispatch_feature(FeatureCommand::SetObjectFilter { layer:LayerId::new(high_name.clone()), column, value:[filter[0],value.max(filter[0])] });
                                        }}/>
                                </div>
                            }
                        })).collect_view()}
                    </div></details>
                    {(layer.visible&&layer.plane_decimated.iter().any(|(_,value)|*value)).then(||view!{<div class="feature-inspection">{format!("XZ/YZ: sampled {} of {} / {} of {} in slab",layer.plane_points.xz.len(),layer.plane_totals.xz,layer.plane_points.yz.len(),layer.plane_totals.yz)}</div>})}
                    {selected_id.map(|id|(id,layer.selected.as_ref().and_then(|selected|selected.values.get("toggled")).and_then(|v|v.as_bool()).unwrap_or(true))).map(|(id,toggled)|{let toggle_name=name.clone();let delete_object_name=name.clone();view!{<div class="row"><button class="plain-button" on:click=move|_|session.mutate_object_review(toggle_name.clone(),vec![id],if toggled{ReviewOperation::Exclude}else{ReviewOperation::Include})>{if toggled{"Exclude"}else{"Include"}}</button><button class="plain-button" on:click=move|_|session.mutate_object_review(delete_object_name.clone(),vec![id],ReviewOperation::Delete)>"Delete object"</button></div>}})}
                    {layer.selected.clone().map(|selected|view!{<ObjectInspectionTable value=selected.values/>})}
                </LayerCardShell>
            }}/>
            {move||session.resources.measurements().object_marker_stats().get().filter(|_|session.resources.measurements().object_layers().get().iter().any(|v|v.visible)).map(|(shown,total)|view!{<div class="feature-inspection" title="Above the 3D budget a deterministic hash of each object ID selects an unbiased sample">{if shown<total{format!("3D: showing {shown} of {total} detections (sampled)")}else{format!("3D: showing all {total} detections")}}</div>})}
            <Show when=move||!session.resources.features().label_layers().get().is_empty()><button class="plain-button" on:click=move|_|{let labels=session.resources.features().label_layers().get_untracked();let objects=session.resources.measurements().object_layers().get_untracked();if let(Some(label),Some(object))=(labels.first(),objects.first()){session.count_regions(label.summary.name.clone(),object.summary.name.clone())}}>"Count objects by atlas region"</button></Show>
            <Show when=move||!session.resources.features().region_counts().get().is_empty()><div class="region-counts">{move||session.resources.features().region_counts().get().into_iter().take(100).map(|row|view!{<div><span>{row.acronym.or(row.name).unwrap_or_else(||format!("ID {}",row.id))}</span><strong>{row.count}</strong></div>}).collect_view()}</div></Show>
            </div>
        </Show>
        <Show when=move||compiled(UiCapability::Overlay(OverlayCapability::Labels)) && !session.resources.features().segmentation_trash().get().is_empty()>
            <div class="layer-block"><details><summary>"Segmentation trash"</summary>
                {move||session.resources.features().segmentation_trash().get().into_iter().map(|entry|{let id=entry.id.clone();view!{<div class="row trash-entry"><span>{format!("{}{}{}",entry.name,if entry.labels{" · labels"}else{""},if entry.objects{" · objects"}else{""})}</span><button class="plain-button" on:click=move|_|session.restore_segmentation(id.clone())>"Restore"</button></div>}}).collect_view()}
            </details></div>
        </Show>
    }
}

#[component]
fn LandmarkControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    let active = move || {
        session.editor_layers(true).into_iter().find(|layer| {
            layer.kind == AnnotationLayerKind::Landmark
                && Some(layer.id) == session.editor_target(true).layer
        })
    };
    let selected = move || {
        active().and_then(|layer| {
            layer.annotations.into_iter().find(|item| {
                Some(item.id) == session.editor_target(true).selected
                    && matches!(
                        item.semantic,
                        Some(newvolim_protocol::AnnotationSemantic::Landmark(_))
                    )
            })
        })
    };
    view! {
        <div class="annotation-editor-panel" on:pointerdown=move |_|{session.activate_annotation_editor(true);} on:focusin=move |_|{session.activate_annotation_editor(true);}>
        <div class="card-header section-card-header">
            <button class="card-disclosure" aria-label="Show or hide landmark settings"
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|value| *value = !*value)>
                {move || if expanded.get() { "▼" } else { "▶" }}
            </button>
            <h3>"Landmarks"</h3>
            <button class="plain-button compact-button" disabled=move || session.readonly()
                on:click=move |_| if let Ok(Some(name)) = window().prompt_with_message_and_default(
                    "Name for the new landmark layer", "landmarks"
                ) {
                    let name = name.trim();
                    if !name.is_empty() { session.create_landmark_layer(name.to_owned()); }
                }>"New layer"</button>
            <Show when=move || active().is_some()>
                <CardMenu on_delete=Callback::new(move |_| session.remove_annotation_layer())/>
            </Show>
        </div>
        <Show when=move || expanded.get()>
            <AnnotationSourceControl landmarks=true/>
            <div class="row">
                <select aria-label="Active landmark layer" on:change=move |ev| {
                    session.annotations.select_layer(event_target_value(&ev).parse().ok());
                    session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkSelect));
                }>
                    <option value="">"Select landmark layer…"</option>
                    {move || session.editor_layers(true).into_iter()
                        .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
                        .map(|layer| view! {
                            <option value=layer.id.to_string()
                                prop:selected=move || session.editor_target(true).layer == Some(layer.id)>{layer.name}</option>
                        }).collect_view()}
                </select>
            </div>
            <Show when=move || active().is_some()>
                <div class="row">
                    <input type="text" class="annotation-name" aria-label="Landmark save target"
                        prop:value=move || active().map(|layer| layer.save_target).unwrap_or_default()
                        on:input=move |ev| {
                            let target = event_target_value(&ev);
                            if let Some(layer) = session.resources.annotations().layer.get_untracked() {
                                session.resources.annotations().change_layer_save_target(layer, target);
                            }
                        }/>
                    <button class="plain-button" on:click=move |_| session.save_annotations()>"Save"</button>
                </div>
                <label class="hint"><input type="checkbox"
                    prop:checked=move || active().is_some_and(|layer| layer.visible)
                    on:change=move |ev| session.set_annotation_visibility(event_target_checked(&ev))/>
                    " Show layer"
                </label>
                <div class="hint">{move || active().map(|layer| format!(
                    "{} landmarks{} · {}",
                    layer.annotations.len(),
                    if layer.dirty { " • unsaved" } else { "" },
                    layer.source_revision
                )).unwrap_or_default()}</div>
                <div class="annotation-list">
                    {move || active().map(|layer| layer.annotations.into_iter().filter_map(|item| {
                        let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = item.semantic.as_ref() else { return None; };
                        let id = item.id;
                        let label = item.name.clone().unwrap_or_else(|| landmark.landmark_id.clone());
                        let kind = landmark.landmark_type.clone().unwrap_or_default();
                        Some(view! { <button class="annotation-row"
                            class:active=move || session.editor_target(true).selected == Some(id)
                            title=format!("{} {}", landmark.landmark_id, kind)
                            on:click=move |_| {
                                session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id)));
                                session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkSelect));
                            }>{if kind.is_empty() { label } else { format!("{label} · {kind}") }}</button> })
                    }).collect_view()).unwrap_or_default()}
                </div>
                <Show when=move || selected().is_some()>
                    <div class="annotation-edit">
                        <label>"Name" <input type="text" aria-label="Selected landmark name"
                            prop:value=move || selected().and_then(|item| item.name).unwrap_or_default()
                            on:change=move |ev| { let value = event_target_value(&ev); session.edit_selected_annotation(|item| item.name = (!value.trim().is_empty()).then_some(value)); }/>
                        </label>
                        <label>"Type" <input type="text" aria-label="Selected landmark type"
                            prop:value=move || selected().and_then(|item| match item.semantic {
                                Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) => landmark.landmark_type,
                                _ => None,
                            }).unwrap_or_default()
                            on:change=move |ev| { let value = event_target_value(&ev); session.edit_selected_annotation(|item| {
                                item.label = value.clone();
                                if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = item.semantic.as_mut() {
                                    landmark.landmark_type = (!value.trim().is_empty()).then_some(value);
                                }
                            }); }/>
                        </label>
                        <div class="hint">{move || selected().and_then(|item| match item.semantic {
                            Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) => Some(match landmark.position {
                                LandmarkPosition::D2 { coordinates: [x, y] } => format!("x {x:.3} · y {y:.3}"),
                                LandmarkPosition::D3 { coordinates: [x, y, z] } => format!("x {x:.3} · y {y:.3} · z {z:.3}"),
                            }),
                            _ => None,
                        }).unwrap_or_default()}</div>
                        <div class="row">
                            <button class="plain-button" on:click=move |_| session.resources.annotations().dispatch(AnnotationCommand::SelectTool(AnnotationTool::LandmarkRelocate))>"Relocate"</button>
                            <button class="plain-button" on:click=move |_| if let Some(id) = session.resources.annotations().selected.get_untracked() { session.delete_annotation(id); }>"Delete"</button>
                        </div>
                    </div>
                </Show>
            </Show>
        </Show>
        </div>
    }
}

#[component]
fn AnnotationControls() -> impl IntoView {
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
                <label>"Type" <select aria-label="Object type for new annotations" on:change=move |ev| session.resources.annotations().select_object_type(ObjectType::parse(&event_target_value(&ev)))>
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
                {move || active().map(|layer| qupath::in_tree_order(&layer.annotations).into_iter().take(200).map(|(item, depth)| {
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
                        on:change=move |ev| { let kind = ObjectType::parse(&event_target_value(&ev)); session.edit_selected_annotation(|item| item.object_type = kind); }>
                        <option value="annotation">"annotation"</option><option value="detection">"detection"</option>
                        <option value="cell">"cell"</option><option value="tile">"tile"</option><option value="tmaCore">"TMA core"</option>
                    </select></label>
                    <label>"Color" <input type="color" aria-label="Selected annotation color" prop:value=move || color_hex(selected().and_then(|item| item.color).unwrap_or([255, 216, 72]))
                        on:change=move |ev| { if let Some(color) = parse_color_hex(&event_target_value(&ev)) { session.edit_selected_annotation(|item| item.color = Some(color)); } } /></label>
                    <label>"Stroke width" <input type="number" min="0" step="0.5" aria-label="Selected stroke width" placeholder="geometric" disabled=move || selected().is_some_and(|item| item.semantic.is_some())
                        prop:value=move || selected().and_then(|item| item.stroke_width).map(|value| value.to_string()).unwrap_or_default()
                        on:change=move |ev| { let width = event_target_value(&ev).parse::<f64>().ok().filter(|value| *value > 0.0); session.edit_selected_annotation(|item| item.stroke_width = width); } /></label>
                    <label>"Z start" <input type="number" min="0" step="1" aria-label="Selected Z plane" prop:value=move || selected().map(|item| item.plane.z.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(z) = event_target_value(&ev).parse::<i32>() { session.edit_selected_annotation(|item| item.plane.z = z.max(0)); } } /></label>
                    <label>"Z span" <input type="number" min="0" step="1" aria-label="Selected Z extent" prop:value=move || selected().map(|item| item.z_extent.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(span) = event_target_value(&ev).parse::<u32>() { session.edit_selected_annotation(|item| item.z_extent = span); } } /></label>
                    <label>"T span" <input type="number" min="0" step="1" aria-label="Selected time extent" prop:value=move || selected().map(|item| item.t_extent.to_string()).unwrap_or_default()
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
                    format!("{}/geojson", annotation_layer_url(&session.origin.get(), &dataset, layer))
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

/// "Build pyramid" for a dataset whose storage the viewer refuses: submits
/// `dataset.build-pyramid`, shows its progress in place, and the session reopens the dataset
/// when it succeeds. Offered only when the server lists the job definition (it lists only what
/// the signed-in user may submit), and the wording follows what the job can and cannot fix.
#[component]
pub(in crate::app) fn BuildPyramidAction(dataset: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let dataset = StoredValue::new(dataset);
    let available = move || {
        session
            .job_store
            .definitions()
            .get()
            .iter()
            .any(|definition| definition.id == BUILD_PYRAMID_DEFINITION)
    };
    view! {
        <Show when=available>
            {move || {
                let target = dataset.get_value();
                let job = session.job_store.pyramid().get().filter(|job| job.dataset == target);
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
                                            session.route.apply(crate::app::RouteCommand::PageOpened(WorkspacePage::Jobs));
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
                    on:click=move |_| { let next=!expanded(); session.resources.presentation().apply(crate::app::PresentationCommand::LayerCardDisclosure { id: layer_id, expanded: next }); }>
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
