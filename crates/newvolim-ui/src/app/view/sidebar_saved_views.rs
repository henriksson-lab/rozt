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

/// Saved views in the View ribbon: Share and Save as buttons, the saved views and shared
/// links in a popover. (Plane bookmarks, which only move panes, stay in the active-pane group.)
#[component]
pub(in crate::app) fn BookmarkRibbon() -> impl IntoView {
    let session = expect_context::<Session>();
    let popover_style = RwSignal::new(String::new());
    view! {
        <crate::app::view::ribbon::RibbonGroup label="Saved views">
            <button class="plain-button" title="Create a link to the current view" on:click=move |_|session.share_current_view()>"Share"</button>
            <button class="plain-button" title="Save the current view as a bookmark" on:click=move |_|{
                if let Ok(Some(name))=window().prompt_with_message_and_default("Bookmark name","View") {
                    let name=name.trim(); if !name.is_empty(){session.create_bookmark(name.into())}
                }
            }>"Save"</button>
            <details class="card-menu saved-views-menu"
                on:toggle=move |ev| {
                    // The ribbon body clips overflow; the popover is fixed under its button.
                    let details = event_target::<web_sys::HtmlElement>(&ev);
                    let rect = details.get_bounding_client_rect();
                    popover_style.set(format!("position:fixed;left:{:.0}px;top:{:.0}px;right:auto", rect.left(), rect.bottom() + 2.0));
                }>
                <summary title="Saved views and shared links" style="width:auto;padding:0 6px;font-size:12px">
                    {move || format!("Views ({}) ▾", session.resources.presentation().bookmarks().get().len())}</summary>
                <div class="card-menu-popover saved-views-popover" style=move || popover_style.get()>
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
                </div>
            </details>
        </crate::app::view::ribbon::RibbonGroup>
    }
}

#[component]
pub(super) fn MovieControls(#[prop(optional)] initially_expanded: bool) -> impl IntoView {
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
                    let movie_origin=session.identity.origin().get_untracked();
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
