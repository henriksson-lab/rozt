//! Same-field image groups presented as ordinary channels with independent source bindings.

use super::channel_components::ChannelRow;
use super::sidebar_components::LayerCard;
use crate::app::application::image_group_controller::ImageGroupController;
use crate::app::application::session::Session;
use crate::scene_requests::SceneMutation;
use leptos::prelude::*;
use newvolim_protocol::LayerChannelSummary;

#[component]
pub(in crate::app) fn ImageGroupControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let controller = ImageGroupController::new(
        session.identity.origin(),
        session.identity.dataset(),
        Callback::new(move |(request, default_enabled)| {
            session.queue_scene_mutation(SceneMutation::AddCompanion {
                request,
                default_enabled,
            });
        }),
    );
    let choice = RwSignal::new(String::new());

    Effect::new(move |_| {
        let _ = session.identity.dataset().get();
        let _ = session.identity.origin().get();
        choice.set(String::new());
        controller.refresh();
    });
    // Loading companions before the primary descriptor arrives would let an older one-layer
    // descriptor overwrite their channel controls.
    Effect::new(move |_| {
        let _ = controller.images().get();
        let layers = session.resources.workspace().layers.get();
        controller.reconcile(&layers);
    });
    on_cleanup(move || controller.retire());
    // One batched source label/object presence request for datasets new to this view, so each
    // image card can decide whether to offer its labels/objects section without a manifest.
    let presence_requested = StoredValue::new(std::collections::HashSet::<String>::new());
    Effect::new(move |previous_origin: Option<String>| {
        let origin = session.identity.origin().get();
        if previous_origin.as_ref() != Some(&origin) {
            presence_requested.set_value(Default::default());
        }
        let known = session.resources.placement().source_feature_presence().get_untracked();
        let missing = session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .map(|layer| layer.dataset_id.clone())
                .filter(|dataset| {
                    !dataset.is_empty()
                        && !known.contains_key(dataset)
                        && !presence_requested.with_value(|requested| requested.contains(dataset))
                })
                .collect::<std::collections::BTreeSet<_>>()
        });
        if !missing.is_empty() {
            presence_requested.update_value(|requested| requested.extend(missing.iter().cloned()));
            session.request_source_feature_presence(missing.into_iter().collect());
        }
        origin
    });

    let already_loaded = move || {
        session
            .resources
            .workspace()
            .layers
            .get()
            .iter()
            .any(|layer| layer.dataset_id == choice.get())
    };
    view! {
        <For each=move || {
            let companions=controller.images().get().into_iter().filter(|peer| peer.same_field).map(|peer| peer.dataset_id).collect();
            let groups=crate::channel_groups::display_groups(session.resources.workspace().layers.get(),&companions);
            let count=groups.len();
            groups.into_iter().enumerate().map(|(index,group)| {
                // Cards capture their layer ids, visibility and field presence when built; a scene
                // reinstall renumbers ids (e.g. restoring a shared view), so all are in the key.
                let key=group.iter().map(|layer|format!("{}\u{1e}{}\u{1e}{}\u{1e}{}",layer.instance_id,layer.layer_id,layer.visible,layer.deformation.is_some())).collect::<Vec<_>>().join("\u{1f}");
                (key,group,index,count)
            }).collect::<Vec<_>>()
        } key=|(key,_,_,_)|key.clone() children=move |(_,mut group,index,count)| {
            if group.len()>1 { view! { <ChannelGroupCard layers=group/> }.into_any() }
            else { let layer=group.remove(0); view! { <LayerCard layer=layer can_move_up={index>0} can_move_down={index+1<count}/> }.into_any() }
        }/>
        <Show when=move || controller.error().get().is_some()>
            <p class="hint">{move || controller.error().get().unwrap_or_default()}</p>
        </Show>
        <Show when=move || controller.images().get().iter().any(|peer| !peer.same_field)>
            <details class="other-group-images">
                <summary>"Other images…"</summary>
                <div class="row add-image-instance">
                    <select aria-label="Other image in this group" prop:value=move || choice.get()
                        on:change=move |event| choice.set(event_target_value(&event))>
                        <option value="">"Choose image…"</option>
                        {move || controller.images().get().into_iter().filter(|peer| !peer.same_field).map(|peer| view! {
                            <option value=peer.dataset_id>{peer.name}</option>
                        }).collect_view()}
                    </select>
                    <button class="accent-button" disabled=move || choice.get().is_empty() || already_loaded()
                        on:click=move |_| session.add_layer(choice.get_untracked())>"Add image"</button>
                </div>
            </details>
        </Show>
    }
}

#[component]
fn ChannelGroupCard(layers: Vec<LayerChannelSummary>) -> impl IntoView {
    view! {
        <div class="feature-card image-layer-card channel-group-card">
            <div class="card-header"><strong>"Channels"</strong></div>
            {layers.iter().flat_map(|layer| layer.channels.iter().cloned().map(move |channel| (layer.layer_id,channel))).map(|(layer_id,channel)|view! {
                <ChannelRow layer_id=layer_id channel=channel/>
            }).collect_view()}
            <details class="channel-source-info">
                <summary>"Image sources"</summary>
                {layers.into_iter().map(|layer|view! {
                    <div class="hint" title=layer.source_path>{layer.name}{layer.storage.map(|storage|format!(" · {}",storage.dtype))}</div>
                }).collect_view()}
            </details>
        </div>
    }
}
