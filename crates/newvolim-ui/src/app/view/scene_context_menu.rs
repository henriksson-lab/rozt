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
    let deform_editor = use_context::<crate::app::features::deformation::DeformationEditor>();
    let pose_tool = use_context::<crate::app::features::layer_pose::PoseTool>();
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
                        {pose_tool.filter(|_| is_plane).map(|tool| {
                            let pivot = state.plane_position.as_ref().map(|position| position.physical_xyz);
                            let picked_layer = match state.hits.get(selected).map(|hit| hit.target.clone()) {
                                Some(SceneObjectTarget::ImageChannel { layer_id, .. }) => session.resources.workspace().layers.with_untracked(|layers| {
                                    layers.iter().find(|layer| layer.layer_id == layer_id && layer.layer_id != 0)
                                        .map(|layer| (layer.instance_id.clone(), layer.name.clone()))
                                }),
                                _ => None,
                            };
                            let picked_instance = picked_layer.as_ref().map(|(instance, _)| instance.clone());
                            let menu_plane = state.plane;
                            view! {
                                <div class="pose-menu-actions">
                                    {picked_layer.clone().map(|(instance, name)| view! {
                                        <button type="button" class="plain-button"
                                            title="Transform this image with the gizmo in the 2D panes: drag its centre to move, its ring to rotate, its square to move the pivot; arrows and , . nudge; Esc ends. Shift-click adds it to the images already selected."
                                            on:click=move |ev: web_sys::MouseEvent| {
                                                if ev.shift_key() {
                                                    tool.toggle_member(session, instance.clone());
                                                } else if let Some(plane) = menu_plane {
                                                    crate::app::features::layer_pose::arm_at(session, tool, instance.clone(), plane, pivot);
                                                } else {
                                                    tool.arm(session, Some(instance.clone()));
                                                }
                                                if let Some(editor) = deform_editor { editor.set_target(Some(instance.clone())); }
                                                let count = tool.members_untracked().len();
                                                session.set_ui_status(if count > 1 {
                                                    format!("Transforming {count} images together: drag the gizmo centre to move, the ring to rotate; Esc when done")
                                                } else {
                                                    format!("Transforming {name}: drag the gizmo centre to move, the ring to rotate; Esc when done")
                                                });
                                                controller.close();
                                            }>"Select for transform"</button>
                                    })}
                                    {picked_layer.filter(|_| tool.target().get_untracked().is_some()).map(|(instance, _)| {
                                        let member = tool.is_member(&instance);
                                        view! {
                                            <button type="button" class="plain-button"
                                                title=if member { "Leave the others selected and take this image out of the set moved together" } else { "Move and rotate this image together with the images already selected" }
                                                on:click=move |_| {
                                                    tool.toggle_member(session, instance.clone());
                                                    let count = tool.members_untracked().len();
                                                    session.set_ui_status(format!("{count} image{} selected for transform", if count == 1 { "" } else { "s" }));
                                                    controller.close();
                                                }>{if member { "Remove from transform selection" } else { "Add to transform selection" }}</button>
                                        }
                                    })}
                                    {pivot.map(|pivot| {
                                        // The armed set's pivot; without an armed set, the picked image's.
                                        let armed = tool.target().get_untracked().is_some();
                                        let picked = picked_instance.clone();
                                        (armed || picked.is_some()).then(|| view! {
                                            <button type="button" class="plain-button" title="Rotate the transformed image(s) about this point"
                                                on:click=move |_| {
                                                    if !tool.set_armed_pivot(Some(pivot)) {
                                                        if let Some(owner) = picked.as_deref() { tool.set_pivot_of(owner, Some(pivot)); }
                                                    }
                                                    controller.close();
                                                }>"Set pivot here"</button>
                                        })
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
                                on:change=move |ev|{if let Ok(index)=event_target_value(&ev).parse::<usize>() {controller.select(session,index);select_picked_layer(session,deform_editor,index);}}>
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

/// Choosing an image channel in the pick menu also selects its image layer (the Deform tab's
/// target and the highlighted layer card).
fn select_picked_layer(
    session: Session,
    editor: Option<crate::app::features::deformation::DeformationEditor>,
    index: usize,
) {
    let controller = session.scene_context();
    let Some(editor) = editor else {
        return;
    };
    let Some(SceneObjectTarget::ImageChannel { layer_id, .. }) = controller
        .menu()
        .get_untracked()
        .and_then(|menu| menu.hits.get(index).map(|hit| hit.target.clone()))
    else {
        return;
    };
    let instance = session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .map(|layer| layer.instance_id.clone())
    });
    if instance.is_some() {
        editor.set_target(instance);
    }
}
