//! Small picked-object editor; it uses the same commands and state as the sidebar.
use crate::app::application::session::Session;
use crate::overlay_colors::{color_hex, parse_color_hex};
use leptos::prelude::*;
use newvolim_api_contracts::endpoints::SceneObjectTarget;

#[component]
pub(in crate::app) fn SceneContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    let controller = session.scene_context();
    let surfaces = session.surface_controller();
    let menu = controller.menu();
    let selection = use_context::<crate::app::features::selection::Selection>();
    Effect::new(move || {
        let _ = session.identity.dataset().get();
        let _ = session.identity.origin().get();
        controller.close();
    });
    // Asynchronous label inspection keeps its existing object actions authoritative.
    Effect::new(move || {
        if session.resources.measurements().object_context_menu().get().is_some() {
            controller.close();
        }
    });
    let escape = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() == "Escape" && menu.get_untracked().is_some() {
            ev.prevent_default();
            controller.close();
        }
    });
    on_cleanup(move || {
        escape.remove();
    });
    view! { <Show when=move || menu.get().is_some()>
        <div class="scene-context-backdrop" style="position:fixed;inset:0;z-index:2000"
            on:pointerdown=move |_|controller.close()
            on:contextmenu=move |ev| {ev.prevent_default();controller.close();}>
            {move || menu.get().map(|state| {
                let viewport=window();let max_x=viewport.inner_width().ok().and_then(|v|v.as_f64()).unwrap_or(1000.) as i32-320;
                let max_y=viewport.inner_height().ok().and_then(|v|v.as_f64()).unwrap_or(800.) as i32-360;
                let x=state.client[0].min(max_x).max(8);let y=state.client[1].min(max_y).max(8);
                let is_plane=state.plane.is_some();
                let title=if is_plane { "2D image" } else { "3D object" };
                let dialog_label=if is_plane { "2D image display" } else { "3D object display" };
                let close_label=if is_plane { "Close 2D image menu" } else { "Close 3D object menu" };
                let select_label=if is_plane { "2D image channel at pointer" } else { "3D object at pointer" };
                let selected=state.selected;
                let can_copy=state.copy_position_text().is_some();
                let copy_feedback=state.copy_feedback.clone();
                let target=state.hits.get(selected).map(|h|h.target.clone());
                view! { <div class="object-context-menu scene-object-context-menu" role="dialog" aria-label=dialog_label
                    style=format!("position:fixed;left:{x}px;top:{y}px;width:280px;max-height:calc(100vh - {bottom}px);overflow:auto;padding:12px",bottom=y+8)
                    on:pointerdown=move |ev|ev.stop_propagation()
                    on:contextmenu=move |ev|{ev.prevent_default();ev.stop_propagation();}
                    on:wheel=move |ev|ev.stop_propagation()>
                    <div class="card-header"><strong>{title}</strong><button class="plain-button" aria-label=close_label on:click=move |_|controller.close()>"✕"</button></div>
                        {can_copy.then(|| view! {
                            <button type="button" class="plain-button"
                                on:click=move |_|controller.copy_position()>"Copy position"</button>
                        })}
                        {copy_feedback.map(|message|view!{<p role="status">{message}</p>})}
                        {selection.map(|selection| {
                            // Selection actions: the picked image (the menu's "Object at pointer")
                            // and the current selection. The same model as clicking in the panes.
                            let tool = selection.pose();
                            let pivot = state.plane_position.as_ref().map(|position| position.physical_xyz);
                            let picked_layer = match state.hits.get(selected).map(|hit| hit.target.clone()) {
                                Some(SceneObjectTarget::ImageChannel { layer_id, .. }) => session.resources.workspace().layers.with_untracked(|layers| {
                                    layers.iter().find(|layer| layer.layer_id == layer_id)
                                        .map(|layer| (layer.instance_id.clone(), crate::app::features::selection::display_name(layer)))
                                }),
                                _ => None,
                            };
                            let menu_plane = state.plane;
                            let has_selection = !selection.is_empty_untracked();
                            let transformable = tool.is_armed();
                            view! {
                                <div class="pose-menu-actions">
                                    {picked_layer.clone().map(|(instance, name)| {
                                        let member = untrack(|| tool.is_selected(&instance));
                                        let select_instance = instance.clone();
                                        view! {
                                            {(!member).then(|| view! {
                                                <button type="button" class="plain-button"
                                                    title="Select this image (the gizmo appears: drag its centre to move, its ring to rotate)"
                                                    on:click=move |_| {
                                                        selection.clear();
                                                        match (menu_plane, pivot) {
                                                            (Some(plane), Some(point)) => crate::app::features::layer_pose::select_at(session, tool, select_instance.clone(), plane, Some(point)),
                                                            _ => tool.select_only(session, Some(select_instance.clone())),
                                                        }
                                                        controller.close();
                                                    }>{format!("Select {name}")}</button>
                                            })}
                                            {(member || has_selection).then(|| view! {
                                                <button type="button" class="plain-button"
                                                    title=if member { "Keep the rest of the selection and take this image out" } else { "Select this image too; selected images move and rotate together" }
                                                    on:click=move |_| {
                                                        tool.toggle(session, instance.clone());
                                                        controller.close();
                                                    }>{if member { "Remove from selection" } else { "Add to selection" }}</button>
                                            })}
                                        }
                                    })}
                                    {(transformable && pivot.is_some()).then(|| view! {
                                        <button type="button" class="plain-button" title="Rotate the selected image(s) about this point"
                                            on:click=move |_| {
                                                tool.set_armed_pivot(pivot);
                                                controller.close();
                                            }>"Rotate about this point"</button>
                                    })}
                                    {transformable.then(|| view! {
                                        <button type="button" class="plain-button" title="Put the selected image(s) back where they were loaded (undo with Ctrl+Z)"
                                            on:click=move |_| {
                                                crate::app::features::layer_pose::reset_selection(session, tool);
                                                controller.close();
                                            }>"Reset position"</button>
                                    })}
                                    {has_selection.then(|| view! {
                                        <button type="button" class="plain-button" title="Select nothing (Esc)"
                                            on:click=move |_| {
                                                selection.clear();
                                                controller.close();
                                            }>"Clear selection"</button>
                                    })}
                                </div>
                            }
                        })}
                    {if state.loading {view!{<p>"Finding objects…"</p>}.into_any()}
                     else if let Some(error)=state.error {view!{<p class="error">{error}</p>}.into_any()}
                     else if state.hits.is_empty() {view!{<p>{if is_plane { "No visible image channel here." } else { "No mesh or image volume here." }}</p>}.into_any()}
                     else {view!{
                        <label>"Object at pointer"
                            <select aria-label=select_label prop:value=selected.to_string()
                                on:change=move |ev|{if let Ok(index)=event_target_value(&ev).parse::<usize>() {controller.select(session,index);}}>
                                {state.hits.into_iter().enumerate().map(|(index,hit)| {
                                    let kind=match hit.target {SceneObjectTarget::Mesh{..}=>"Mesh",SceneObjectTarget::ImageChannel{..}=>if is_plane { "Image channel" } else { "Image volume" }};
                                    view!{<option value=index.to_string() selected=(index==selected)>{format!("{kind} · {}",hit.label)}</option>}
                                }).collect_view()}
                            </select>
                        </label>
                        {match target {
                            Some(SceneObjectTarget::Mesh{id})=>view!{
                                {move || surfaces.rows().get().into_iter().find(|a|a.id.0==id)
                                    .map(|item|view!{<super::surface_controls::SurfaceDisplayEditor item=item/>})}
                            }.into_any(),
                            Some(SceneObjectTarget::ImageChannel{layer_id,channel})=>view!{
                                <div class="hint">{if is_plane { "Images with displayed signal at this point" } else if can_copy { "Picked on the displayed isosurface" } else { "Images with displayed signal along the ray; set the channel to Isosurface to copy a surface position" }}</div>
                                <ImageChannelDisplayEditor layer_id=layer_id channel=channel/>
                            }.into_any(),
                            None=>().into_any(),
                        }}
                     }.into_any()}}
                </div>}
            })}
        </div>
    </Show> }
}

#[component]
fn ImageChannelDisplayEditor(layer_id: u64, channel: u32) -> impl IntoView {
    let session = expect_context::<Session>();
    view! { {move || session.resources.workspace().layers.get().into_iter().find(|l|l.layer_id==layer_id)
    .and_then(|l|l.channels.into_iter().find(|c|c.source_index==channel)).map(|item|{
        let opacity=RwSignal::new((item.opacity*100.).round() as u32);
        view!{<div class="annotation-edit">
            <label><input type="checkbox" aria-label="Show picked image channel" prop:checked=item.enabled disabled=move||session.readonly()
                on:change=move|ev| {
                    if let Some(mut state)=current_channel(session,layer_id,channel){state.enabled=event_target_checked(&ev);session.set_channel(layer_id,channel,state);}
                }/>" Show"</label>
            <label>"Opacity "<input type="range" min="0" max="100" step="1" aria-label="Picked image opacity" prop:value=move||opacity.get().to_string() disabled=move||session.readonly()
                on:input=move|ev|{if let Ok(v)=event_target_value(&ev).parse::<u32>(){opacity.set(v);}}
                on:change=move|_|{if let Some(mut state)=current_channel(session,layer_id,channel){state.opacity=opacity.get_untracked() as f32/100.;session.set_channel(layer_id,channel,state);}}/>
                <span>{move||format!("{}%",opacity.get())}</span></label>
            <label>"Color "<input type="color" aria-label="Picked image color" prop:value=color_hex(item.color_srgb) disabled=move||session.readonly()
                on:change=move|ev|{if let (Some(color),Some(mut state))=(parse_color_hex(&event_target_value(&ev)),current_channel(session,layer_id,channel)){state.color_srgb=color;session.set_channel(layer_id,channel,state);}}/></label>
        </div>}
    })} }
}
fn current_channel(
    session: Session,
    layer_id: u64,
    channel: u32,
) -> Option<newvolim_protocol::ChannelStateInput> {
    session
        .resources
        .workspace()
        .layers
        .get_untracked()
        .into_iter()
        .find(|l| l.layer_id == layer_id)
        .and_then(|l| l.channels.into_iter().find(|c| c.source_index == channel))
        .map(|c| c.to_input())
}
