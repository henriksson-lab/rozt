//! Common-channel discovery for registration drafts.

use super::form_state::RegistrationJobDraft;
use crate::app::services::http_client::get_route;
use leptos::prelude::*;
use leptos::task::spawn_local;

#[derive(Clone, Copy)]
pub(super) struct RegistrationChannelCoordinator {
    draft: RegistrationJobDraft,
}

impl RegistrationChannelCoordinator {
    pub(super) fn new(draft: RegistrationJobDraft) -> Self {
        Self { draft }
    }

    pub(super) fn refresh(self, origin: String, datasets: Vec<String>) {
        let request_revision = self.draft.channel_revision.get_untracked().wrapping_add(1);
        self.draft.channel_revision.set(request_revision);
        self.draft.channels.set(Vec::new());
        self.draft.channel.set(String::new());
        if datasets.is_empty() || datasets.iter().any(String::is_empty) {
            return;
        }
        spawn_local(async move {
            let mut common: Option<Vec<String>> = None;
            for dataset in datasets {
                let result = async {
                    let target = crate::api::core::route_target::<
                        newvolim_api_contracts::endpoints::DisplayChannels,
                    >(
                        &origin,
                        &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                        &newvolim_protocol::NoParameters {},
                    )?;
                    get_route(&target).await
                }
                .await;
                let Ok(layers) = result else { return };
                let names = layers
                    .first()
                    .map(|layer| {
                        layer
                            .channels
                            .iter()
                            .filter_map(|channel| channel.label.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                common = Some(match common {
                    None => names,
                    Some(old) => old
                        .into_iter()
                        .filter(|name| names.contains(name))
                        .collect(),
                });
            }
            if self.draft.channel_revision.get_untracked() != request_revision {
                return;
            }
            let common = common.unwrap_or_default();
            self.draft
                .channel
                .set(common.first().cloned().unwrap_or_default());
            self.draft.channels.set(common);
        });
    }
}
