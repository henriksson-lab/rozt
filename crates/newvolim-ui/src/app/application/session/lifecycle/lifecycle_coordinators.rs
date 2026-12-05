//! Narrow lifecycle coordinators composed by [`Session`](super::Session).
//! Part of the session lifecycle boundary.
//!
//! These values own authority and transitions, not presentation.  Keeping them independent of
//! `SessionResources` prevents authentication, dataset activation, navigation, and feature
//! invalidation from growing new cross-domain reach through the composition root.

use super::{
    identity_store::SessionIdentityStore,
    requests::{SessionRequestAuthority, WorkspaceRequestController},
    resources::{DatasetActivationAuthority, WorkspaceContextAuthority},
    shell_controller::SessionShellController,
};
use crate::{
    app::{
        core::route_store::{RouteCommand, RouteStore},
        services::{
            feature_store::{FeatureCommand, FeatureEffects},
            job_store::JobStore,
        },
    },
    catalog::CatalogDatasetKey,
    dataset_workspace::DatasetAuthority,
    workspace_route::{update_workspace_url, WorkspacePage, WorkspaceRoute},
};
use leptos::{
    prelude::{Callable, Callback, GetUntracked},
    task::spawn_local,
};

#[derive(Clone, Copy)]
pub(in crate::app) struct ConnectionCoordinator {
    identity: SessionIdentityStore,
    requests: SessionRequestAuthority,
}

impl ConnectionCoordinator {
    pub(in crate::app) const fn new(
        identity: SessionIdentityStore,
        requests: SessionRequestAuthority,
    ) -> Self {
        Self { identity, requests }
    }

    pub(in crate::app) const fn request_authority(self) -> SessionRequestAuthority {
        self.requests
    }

    pub(in crate::app) fn begin_connection(self, origin: String) -> u64 {
        self.requests.begin_connection(origin)
    }

    pub(in crate::app) fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.requests.accepts_connection(generation)
            && self.identity.origin().get_untracked() == origin
    }

    pub(in crate::app) fn begin_auth(self) -> (String, u64, u64) {
        let origin = self.identity.origin().get_untracked();
        let (connection, request) = self.requests.begin_auth();
        (origin, connection, request)
    }

    pub(in crate::app) fn accepts_auth(self, origin: &str, connection: u64, request: u64) -> bool {
        self.identity.origin().get_untracked() == origin
            && self.requests.accepts_auth(connection, request)
    }

    pub(in crate::app) fn begin_catalog(self) -> u64 {
        self.requests.begin_catalog()
    }

    pub(in crate::app) fn accepts_catalog(self, generation: u64) -> bool {
        self.requests.accepts_catalog(generation)
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct DatasetActivationCoordinator {
    authority: DatasetActivationAuthority,
    shell: SessionShellController,
}

impl DatasetActivationCoordinator {
    pub(in crate::app) const fn new(
        authority: DatasetActivationAuthority,
        shell: SessionShellController,
    ) -> Self {
        Self { authority, shell }
    }

    pub(in crate::app) fn bind_descriptor(
        self,
        authority: DatasetAuthority,
        descriptor: newvolim_protocol::DatasetImageDescriptor,
    ) -> bool {
        self.authority.bind_descriptor(authority, descriptor)
    }

    /// Install one catalogue authority after enforcing dirty-owner and transport invariants.
    pub(in crate::app) fn activate(self, authority: DatasetAuthority) -> bool {
        let key = CatalogDatasetKey {
            source_id: authority.source_id.clone(),
            dataset_id: authority.dataset_id.clone(),
        };
        let existing = self.authority.catalog_tab(&authority.origin, &key);
        if existing.as_ref().is_some_and(|owner| {
            owner.id.authority != authority && owner.dirty_annotations
        }) && !leptos::prelude::window()
            .confirm_with_message(
                "This dataset was republished. Discard its unsaved annotations and load the new publication?",
            )
            .unwrap_or(false)
        {
            if let Some(owner) = existing {
                self.authority
                    .block_publication_conflict(&authority.origin, &key);
                if let Some(socket) = owner.render.transport().socket() {
                    let _ = socket.borrow().ws.close();
                }
                owner.render.apply(
                    crate::app::services::render_store::RenderCommand::SocketDetached,
                );
                owner.render.apply(
                    crate::app::services::render_store::RenderCommand::SocketSceneCleared,
                );
            }
            self.shell.status(
                "Dataset was republished; cached state is read-only until you reload it",
            );
            return false;
        }
        if existing
            .as_ref()
            .is_some_and(|owner| owner.id.authority != authority)
        {
            let render = existing.expect("checked above").render;
            render.cancel_async_presentations();
            if let Some(socket) = render.transport().socket() {
                let _ = socket.borrow().ws.close();
            }
            render.apply(crate::app::services::render_store::RenderCommand::SocketDetached);
            render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
        }
        self.authority.activate(authority);
        true
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct WorkspaceNavigationCoordinator {
    route: RouteStore,
    jobs: JobStore,
}

impl WorkspaceNavigationCoordinator {
    pub(in crate::app) const fn new(route: RouteStore, jobs: JobStore) -> Self {
        Self { route, jobs }
    }

    pub(in crate::app) fn restore(self, route: WorkspaceRoute) {
        self.route.restore(route);
    }

    pub(in crate::app) fn show_jobs(self) -> Option<String> {
        self.jobs.presentation().close_form();
        self.route
            .apply(RouteCommand::PageOpened(WorkspacePage::Jobs));
        let selected = self
            .jobs
            .presentation()
            .selected()
            .get_untracked()
            .map(|detail| detail.summary.id);
        update_workspace_url(WorkspacePage::Jobs, None, selected.as_deref());
        selected
    }

    pub(in crate::app) fn show_upload(self) {
        self.jobs
            .presentation()
            .select_form(crate::ui_capabilities::JobFormCapability::Convert);
        self.jobs.clear_selection();
        self.route
            .apply(RouteCommand::PageOpened(WorkspacePage::Jobs));
        update_workspace_url(WorkspacePage::Jobs, None, None);
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct FeatureEffectCoordinator {
    requests: WorkspaceRequestController,
    contexts: WorkspaceContextAuthority,
}

impl FeatureEffectCoordinator {
    pub(in crate::app) const fn new(
        requests: WorkspaceRequestController,
        contexts: WorkspaceContextAuthority,
    ) -> Self {
        Self { requests, contexts }
    }

    /// Reduce, coalesce for one browser turn, and publish only while the captured tab authority
    /// remains current. Domain reducers never receive another domain's store.
    pub(in crate::app) fn dispatch(
        self,
        command: FeatureCommand,
        execute: impl Fn(FeatureEffects) + 'static,
    ) {
        let Some(identity) = self.requests.identity() else {
            return;
        };
        let Some(context) = self.contexts.capture_active() else {
            return;
        };
        if context.projection().id != identity.tab_id {
            return;
        }
        let measurements = context.measurements();
        let features = context.features();
        let effects = match &command {
            FeatureCommand::Label(command) => features.dispatch_label(command),
            FeatureCommand::Proofread(command) => features.dispatch_proofread(command),
            FeatureCommand::Object(command) => measurements.dispatch_object(command),
            FeatureCommand::Measurement(command) => measurements.dispatch_measurement(command),
            FeatureCommand::Tracking(command) => features.dispatch_tracking(command),
            FeatureCommand::Vessel(command) => features.dispatch_vessel(command),
        };
        if !measurements.enqueue_effects(effects) {
            return;
        }
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(0).await;
            if self.requests.accepts_metadata(&identity) {
                execute(measurements.take_effects());
            } else {
                measurements.take_effects();
            }
        });
    }
}
