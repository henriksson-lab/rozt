//! Request generations and stale-response admission shared by UI application controllers.
//! Part of the session lifecycle boundary.

use super::resources::WorkspaceContextAuthority;
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::latest_request::LatestRequestAuthority;
use crate::lifecycle::RequestToken;
use leptos::prelude::{
    GetUntracked, LocalStorage, ReadSignal, StoredValue, UpdateValue, WithValue,
};

/// Copyable handle to the request epochs owned by one browser session.
///
/// Callers can snapshot or advance a named epoch, but cannot write arbitrary generations. This
/// keeps reconnect and latest-request admission monotonic across views and feature controllers.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionRequestAuthority {
    connection: StoredValue<LatestRequestAuthority<String>, LocalStorage>,
    auth: StoredValue<LatestRequestAuthority<u64>, LocalStorage>,
    catalog: StoredValue<LatestRequestAuthority<u64>, LocalStorage>,
}

impl SessionRequestAuthority {
    pub(in crate::app) fn new() -> Self {
        Self {
            connection: StoredValue::new_local(LatestRequestAuthority::default()),
            auth: StoredValue::new_local(LatestRequestAuthority::default()),
            catalog: StoredValue::new_local(LatestRequestAuthority::default()),
        }
    }

    pub(in crate::app) fn connection_generation(self) -> u64 {
        self.connection
            .with_value(LatestRequestAuthority::current_generation)
    }

    pub(in crate::app) fn begin_connection(self, origin: String) -> u64 {
        self.auth.update_value(LatestRequestAuthority::cancel);
        self.catalog.update_value(LatestRequestAuthority::cancel);
        let mut generation = 0;
        self.connection.update_value(|requests| {
            generation = requests.issue(origin).generation();
        });
        generation
    }

    pub(in crate::app) fn accepts_connection(self, generation: u64) -> bool {
        self.connection
            .with_value(|requests| requests.accepts_generation(generation))
    }

    pub(in crate::app) fn begin_auth(self) -> (u64, u64) {
        let connection = self.connection_generation();
        let mut request = 0;
        self.auth.update_value(|requests| {
            request = requests.issue(connection).generation();
        });
        (connection, request)
    }

    pub(in crate::app) fn accepts_auth(self, connection: u64, request: u64) -> bool {
        self.accepts_connection(connection)
            && self
                .auth
                .with_value(|requests| requests.accepts_parts(request, &connection))
    }

    pub(in crate::app) fn begin_catalog(self) -> u64 {
        let connection = self.connection_generation();
        let mut generation = 0;
        self.catalog.update_value(|requests| {
            generation = requests.issue(connection).generation();
        });
        generation
    }

    pub(in crate::app) fn accepts_catalog(self, generation: u64) -> bool {
        let connection = self.connection_generation();
        self.catalog
            .with_value(|requests| requests.accepts_parts(generation, &connection))
    }
}

/// Active-workspace request identity and stale-response admission.
///
/// This controller deliberately owns only the route signals, connection epochs, and per-tab
/// resource authority needed to prove that a response still belongs to the active workspace.
/// Feature controllers can carry it without retaining or calling back into the whole `Session`.
#[derive(Clone, Copy)]
pub(in crate::app) struct WorkspaceRequestController {
    origin: ReadSignal<String>,
    dataset: ReadSignal<Option<String>>,
    requests: SessionRequestAuthority,
    contexts: WorkspaceContextAuthority,
}

impl WorkspaceRequestController {
    pub(in crate::app) fn new(
        origin: ReadSignal<String>,
        dataset: ReadSignal<Option<String>>,
        requests: SessionRequestAuthority,
        contexts: WorkspaceContextAuthority,
    ) -> Self {
        Self {
            origin,
            dataset,
            requests,
            contexts,
        }
    }

    pub(in crate::app) fn identity(self) -> Option<WorkspaceRequestIdentity> {
        let route_name = self.dataset.get_untracked()?;
        let context = self.contexts.capture_active()?;
        let owner = context.projection();
        if !owner.authority_current {
            return None;
        }
        let tab_id = owner.id.clone();
        let owner_token = owner.request_token.clone();
        Some(WorkspaceRequestIdentity {
            connection_generation: self.requests.connection_generation(),
            origin: self.origin.get_untracked(),
            route_name,
            workspace: context.workspace().identity.get_untracked()?,
            tab_id,
            owner_token,
        })
    }

    pub(in crate::app) fn context(self) -> Option<DatasetRequestContext> {
        Some(DatasetRequestContext {
            authority: self,
            identity: self.identity()?,
        })
    }

    pub(in crate::app) fn accepts(self, identity: &WorkspaceRequestIdentity) -> bool {
        self.route_matches(identity)
            && self
                .contexts
                .capture_active()
                .and_then(|context| context.workspace().identity.get_untracked())
                .as_ref()
                == Some(&identity.workspace)
            && self.owner_accepts(identity)
    }

    pub(in crate::app) fn accepts_metadata(self, identity: &WorkspaceRequestIdentity) -> bool {
        let Some(active) = self
            .contexts
            .capture_active()
            .and_then(|context| context.workspace().identity.get_untracked())
        else {
            return false;
        };
        self.route_matches(identity)
            && active.token == identity.workspace.token
            && active.dataset_id == identity.workspace.dataset_id
            && active.publication == identity.workspace.publication
            && self.owner_accepts(identity)
    }

    pub(in crate::app) fn accepts_resource(
        self,
        identity: &WorkspaceRequestIdentity,
        kind: &'static str,
        token: RequestToken,
    ) -> bool {
        self.accepts(identity) && self.contexts.accepts_request(kind, token)
    }

    fn route_matches(self, identity: &WorkspaceRequestIdentity) -> bool {
        connection_epoch_matches(
            self.requests.connection_generation(),
            identity.connection_generation,
        ) && self.origin.get_untracked() == identity.origin
            && self.dataset.get_untracked().as_deref() == Some(identity.route_name.as_str())
    }

    fn owner_accepts(self, identity: &WorkspaceRequestIdentity) -> bool {
        self.contexts.accepts_owner(&identity.tab_id) && !identity.owner_token.cancelled()
    }
}

/// Immutable addressing plus the narrow live authority used to reject stale completions.
#[derive(Clone)]
pub(in crate::app) struct DatasetRequestContext {
    authority: WorkspaceRequestController,
    identity: WorkspaceRequestIdentity,
}

impl DatasetRequestContext {
    pub(in crate::app) fn origin(&self) -> &str {
        &self.identity.origin
    }

    pub(in crate::app) fn dataset(&self) -> &str {
        &self.identity.route_name
    }

    pub(in crate::app) fn identity(&self) -> &WorkspaceRequestIdentity {
        &self.identity
    }

    pub(in crate::app) fn accepts(&self) -> bool {
        self.authority.accepts(&self.identity)
    }

    pub(in crate::app) fn accepts_resource(&self, kind: &'static str, token: RequestToken) -> bool {
        self.authority.accepts_resource(&self.identity, kind, token)
    }
}

fn connection_epoch_matches(current: u64, captured: u64) -> bool {
    current == captured
}

#[cfg(test)]
mod tests {
    use super::connection_epoch_matches;

    #[test]
    fn reconnect_rejects_prior_epoch_even_for_same_origin() {
        assert!(connection_epoch_matches(9, 9));
        assert!(!connection_epoch_matches(10, 9));
    }
}
