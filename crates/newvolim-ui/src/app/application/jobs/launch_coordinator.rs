//! Loading lifecycle for a catalog-created job launch draft.

use crate::app::services::http_client::get_route;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::JobLaunchDraft;

#[derive(Clone, Copy)]
pub(in crate::app) struct JobLaunchCoordinator {
    pub(in crate::app) draft: RwSignal<Option<JobLaunchDraft>>,
    pub(in crate::app) error: RwSignal<Option<String>>,
    pub(in crate::app) loading: RwSignal<bool>,
}

impl JobLaunchCoordinator {
    pub(in crate::app) fn new() -> Self {
        Self {
            draft: RwSignal::new(None),
            error: RwSignal::new(None),
            loading: RwSignal::new(false),
        }
    }

    pub(in crate::app) fn fail(self, message: impl Into<String>) {
        self.error.set(Some(message.into()));
    }

    pub(in crate::app) fn load(
        self,
        origin: String,
        launch_id: String,
        on_loaded: impl FnOnce(JobLaunchDraft) + 'static,
    ) {
        self.loading.set(true);
        self.error.set(None);
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::JobsDraftsGet,
                >(
                    &origin,
                    &newvolim_api_contracts::endpoints::JobPath { id: launch_id },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(draft) => {
                    self.draft.set(Some(draft.clone()));
                    on_loaded(draft);
                }
                Err(message) => self.fail(message.to_string()),
            }
            self.loading.set(false);
        });
    }
}
