//! Same-field image-group discovery and companion-load orchestration.
//!
//! Presentation observes this controller's projections. Endpoint construction, cancellation,
//! stale-response admission, and one-shot companion scheduling remain behind this boundary.

use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::http_client::get_route_abortable;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{GroupImage, ImageInstanceAddRequest, LayerChannelSummary};
use std::collections::HashSet;

#[derive(Clone, Debug, Eq, PartialEq)]
struct ImageGroupRequestKey {
    origin: String,
    dataset: String,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ImageGroupController {
    origin: ReadSignal<String>,
    dataset: ReadSignal<Option<String>>,
    requests: RequestAuthority<ImageGroupRequestKey>,
    images: RwSignal<Vec<GroupImage>>,
    error: RwSignal<Option<String>>,
    attempted: StoredValue<HashSet<String>>,
    loading: StoredValue<bool>,
    add_companion: Callback<(ImageInstanceAddRequest, bool)>,
}

impl ImageGroupController {
    pub(in crate::app) fn new(
        origin: ReadSignal<String>,
        dataset: ReadSignal<Option<String>>,
        add_companion: Callback<(ImageInstanceAddRequest, bool)>,
    ) -> Self {
        Self {
            origin,
            dataset,
            requests: RequestAuthority::new(),
            images: RwSignal::new(Vec::new()),
            error: RwSignal::new(None),
            attempted: StoredValue::new(HashSet::new()),
            loading: StoredValue::new(false),
            add_companion,
        }
    }

    pub(in crate::app) fn images(self) -> ReadSignal<Vec<GroupImage>> {
        self.images.read_only()
    }

    pub(in crate::app) fn error(self) -> ReadSignal<Option<String>> {
        self.error.read_only()
    }

    pub(in crate::app) fn refresh(self) {
        self.requests.retire();
        self.loading.set_value(false);
        self.attempted.set_value(HashSet::new());
        self.images.set(Vec::new());
        self.error.set(None);

        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let key = ImageGroupRequestKey {
            origin: origin.clone(),
            dataset: dataset.clone(),
        };
        let ticket = match self.requests.issue(key.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.error.set(Some(js_error(error)));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::DatasetImageGroup,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::DatasetPath { dataset },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(&key, &ticket) {
                return;
            }
            match result {
                Ok(found) => self.images.set(found),
                Err(error) => self.error.set(Some(error.to_string())),
            }
            self.requests.finish(&ticket);
        });
    }

    /// Schedule each same-field companion once, after the primary descriptor is installed.
    pub(in crate::app) fn reconcile(self, layers: &[LayerChannelSummary]) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        if self.loading.get_value()
            || !layers
                .iter()
                .any(|layer| layer.layer_id == 0 && layer.dataset_id == dataset)
        {
            return;
        }
        let attempted = self.attempted.get_value();
        let missing: Vec<_> = self
            .images
            .get_untracked()
            .into_iter()
            .filter(|peer| {
                peer.same_field
                    && !layers
                        .iter()
                        .any(|layer| layer.dataset_id == peer.dataset_id)
                    && !attempted.contains(&peer.dataset_id)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        self.attempted.update_value(|seen| {
            seen.extend(missing.iter().map(|peer| peer.dataset_id.clone()));
        });
        self.loading.set_value(true);
        for peer in missing {
            self.add_companion.run((
                ImageInstanceAddRequest {
                    dataset_id: peer.dataset_id.clone(),
                    instance_id: format!("channels-{}", peer.dataset_id),
                },
                peer.default_enabled,
            ));
        }
        self.loading.set_value(false);
    }

    pub(in crate::app) fn retire(self) {
        self.requests.retire();
    }

    fn accepts(
        self,
        key: &ImageGroupRequestKey,
        ticket: &crate::app::core::request_authority::RequestTicket<ImageGroupRequestKey>,
    ) -> bool {
        self.requests.accepts(ticket)
            && self.origin.get_untracked() == key.origin
            && self.dataset.get_untracked().as_ref() == Some(&key.dataset)
    }
}
