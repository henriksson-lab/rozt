//! Same-field image groups are presented as ordinary channels with independent source bindings.
//! This is a shared core view model.
use crate::app::application::session::Session;
use crate::app::services::http_client::get_route;
use crate::app::view::channel_components::ChannelRow;
use crate::app::view::sidebar_components::LayerCard;
use crate::scene_requests::SceneMutation;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{GroupImage, ImageInstanceAddRequest, LayerChannelSummary};
use std::collections::HashSet;

#[component]
pub(in crate::app) fn ImageGroupControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let images = RwSignal::new(Vec::<GroupImage>::new());
    let choice = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let generation = StoredValue::new(0_u64);
    let loading = StoredValue::new(false);
    let attempted = StoredValue::new(HashSet::<String>::new());
    Effect::new(move |_| {
        let dataset = session.identity.dataset().get();
        let origin = session.identity.origin().get();
        let ticket = generation.get_value().wrapping_add(1);
        generation.set_value(ticket);
        loading.set_value(false);
        attempted.set_value(HashSet::new());
        images.set(Vec::new());
        choice.set(String::new());
        error.set(None);
        let Some(dataset) = dataset else { return };
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::DatasetImageGroup,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            if generation.get_value() != ticket {
                return;
            }
            match result {
                Ok(found) => images.set(found),
                Err(message) => error.set(Some(message.to_string())),
            }
        });
    });
    // Wait for the primary image descriptor. Loading companions before it arrives would let an
    // older one-layer descriptor overwrite their channel controls.
    Effect::new(move |_| {
        let dataset = session.identity.dataset().get();
        let layers = session.resources.workspace().layers.get();
        let peers = images.get();
        let Some(dataset) = dataset else { return };
        if loading.get_value()
            || !layers
                .iter()
                .any(|l| l.layer_id == 0 && l.dataset_id == dataset)
        {
            return;
        }
        let missing: Vec<_> = peers
            .into_iter()
            .filter(|p| {
                p.same_field
                    && !layers.iter().any(|l| l.dataset_id == p.dataset_id)
                    && !attempted.get_value().contains(&p.dataset_id)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        attempted.update_value(|seen| seen.extend(missing.iter().map(|p| p.dataset_id.clone())));
        loading.set_value(true);
        for peer in missing {
            session.queue_scene_mutation(SceneMutation::AddCompanion {
                request: ImageInstanceAddRequest {
                    dataset_id: peer.dataset_id.clone(),
                    instance_id: format!("channels-{}", peer.dataset_id),
                },
                default_enabled: peer.default_enabled,
            });
        }
        loading.set_value(false);
    });
    let already_loaded = move || {
        session
            .resources
            .workspace()
            .layers
            .get()
            .iter()
            .any(|l| l.dataset_id == choice.get())
    };
    view! {
        <For each=move || {
            let companions=images.get().into_iter().filter(|p| p.same_field).map(|p| p.dataset_id).collect();
            let groups=crate::channel_groups::display_groups(session.resources.workspace().layers.get(),&companions);
            let count=groups.len();
            groups.into_iter().enumerate().map(|(index,mut group)| {
                let key=group.iter().map(|layer|layer.instance_id.as_str()).collect::<Vec<_>>().join("\u{1f}");
                (key,group,index,count)
            }).collect::<Vec<_>>()
        } key=|(key,_,_,_)|key.clone() children=move |(_,mut group,index,count)| {
            if group.len()>1 { view! { <ChannelGroupCard layers=group/> }.into_any() }
            else { let layer=group.remove(0); view! { <LayerCard layer=layer can_move_up={index>0} can_move_down={index+1<count}/> }.into_any() }
        }/>
        <Show when=move || error.get().is_some()>
            <p class="hint">{move || error.get().unwrap_or_default()}</p>
        </Show>
        <Show when=move || images.get().iter().any(|p| !p.same_field)>
            <details class="other-group-images">
                <summary>"Other images…"</summary>
                <div class="row add-image-instance">
                    <select aria-label="Other image in this group" prop:value=move || choice.get()
                        on:change=move |ev| choice.set(event_target_value(&ev))>
                        <option value="">"Choose image…"</option>
                        {move || images.get().into_iter().filter(|p| !p.same_field).map(|p| view! {
                            <option value=p.dataset_id>{p.name}</option>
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
            {layers.iter().flat_map(|l| l.channels.iter().cloned().map(move |c| (l.layer_id,c))).map(|(layer_id,channel)|view! {
                <ChannelRow layer_id=layer_id channel=channel/>
            }).collect_view()}
            <details class="channel-source-info">
                <summary>"Image sources"</summary>
                {layers.into_iter().map(|l|view! {
                    <div class="hint" title=l.source_path>{l.name}{l.storage.map(|s|format!(" · {}",s.dtype))}</div>
                }).collect_view()}
            </details>
        </div>
    }
}
