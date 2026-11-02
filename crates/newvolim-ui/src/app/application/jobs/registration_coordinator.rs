//! Common-channel discovery for registration drafts.

use crate::app::services::http_client::get_route;
use leptos::prelude::*;
use leptos::task::spawn_local;

#[derive(Clone, Copy)]
pub(in crate::app) struct RegistrationChannelCoordinator {
    channel_revision: RwSignal<u64>,
    channels: RwSignal<Vec<String>>,
    channel: RwSignal<String>,
}

impl RegistrationChannelCoordinator {
    pub(in crate::app) fn new(
        channel_revision: RwSignal<u64>,
        channels: RwSignal<Vec<String>>,
        channel: RwSignal<String>,
    ) -> Self {
        Self {
            channel_revision,
            channels,
            channel,
        }
    }

    pub(in crate::app) fn refresh(self, origin: String, datasets: Vec<String>) {
        let request_revision = self.channel_revision.get_untracked().wrapping_add(1);
        self.channel_revision.set(request_revision);
        self.channels.set(Vec::new());
        self.channel.set(String::new());
        if datasets.is_empty() || datasets.iter().any(String::is_empty) {
            return;
        }
        spawn_local(async move {
            let mut common: Option<Vec<String>> = None;
            for dataset in datasets {
                let result = async {
                    let target = crate::transport::core::route_target::<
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
            if self.channel_revision.get_untracked() != request_revision {
                return;
            }
            let common = common.unwrap_or_default();
            self.channel
                .set(common.first().cloned().unwrap_or_default());
            self.channels.set(common);
        });
    }
}
