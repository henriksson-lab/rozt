//! Connection, catalogue, authentication, and active-dataset identity for one browser session.
//! Part of the session lifecycle boundary.
//!
//! Views receive read-only projections. Session lifecycle code changes related fields through one
//! command, so a reconnect or dataset switch cannot expose a half-updated identity tuple.

use crate::catalog::{CatalogDatasetKey, CatalogStore};
use leptos::prelude::*;
use newvolim_protocol::{AuthSession, DatasetList};

#[derive(Clone, Debug)]
pub(super) enum SessionIdentityCommand {
    /// The active dataset's owner (tab) was replaced under the same catalogue key, e.g. a
    /// provisional catalogue authority upgraded to the exact one proved by its descriptor.
    ActiveOwnerReplaced,
    ConnectionChanged(String),
    AuthenticationStarted,
    AuthenticationChecked,
    AuthenticationResolved(AuthSession),
    AuthorityCleared,
    WorkspaceCleared,
    CatalogCleared,
    CatalogHydrationStarted,
    CatalogHydrationFailed,
    CatalogLoaded(DatasetList),
    PlatesLoaded(Vec<newvolim_protocol::PlateListEntry>),
    DatasetLocatorsChanged(Vec<String>),
    OpenDatasetsChanged(Vec<CatalogDatasetKey>),
    DatasetActivated {
        route_name: String,
        key: CatalogDatasetKey,
        open_datasets: Vec<CatalogDatasetKey>,
    },
    ActiveDatasetChanged {
        route_name: String,
        key: CatalogDatasetKey,
    },
    ActiveRouteChanged(String),
    ActiveDatasetCleared,
}

/// Copyable reactive owner for the identity shared by session controllers and presentation.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionIdentityStore {
    origin: RwSignal<String>,
    dataset_locators: RwSignal<Vec<String>>,
    catalog: RwSignal<CatalogStore>,
    dataset: RwSignal<Option<String>>,
    dataset_key: RwSignal<Option<CatalogDatasetKey>>,
    owner_generation: RwSignal<u64>,
    open_datasets: RwSignal<Vec<CatalogDatasetKey>>,
    auth_session: RwSignal<Option<AuthSession>>,
    auth_checked: RwSignal<bool>,
}

impl SessionIdentityStore {
    pub(super) fn new(open_datasets: Vec<CatalogDatasetKey>) -> Self {
        Self {
            origin: RwSignal::new(String::new()),
            dataset_locators: RwSignal::new(Vec::new()),
            catalog: RwSignal::new(CatalogStore::default()),
            dataset: RwSignal::new(None),
            dataset_key: RwSignal::new(None),
            owner_generation: RwSignal::new(0),
            open_datasets: RwSignal::new(open_datasets),
            auth_session: RwSignal::new(None),
            auth_checked: RwSignal::new(false),
        }
    }

    pub(in crate::app) fn origin(self) -> ReadSignal<String> {
        self.origin.read_only()
    }

    pub(in crate::app) fn dataset_locators(self) -> ReadSignal<Vec<String>> {
        self.dataset_locators.read_only()
    }

    pub(in crate::app) fn catalog(self) -> ReadSignal<CatalogStore> {
        self.catalog.read_only()
    }

    pub(in crate::app) fn dataset(self) -> ReadSignal<Option<String>> {
        self.dataset.read_only()
    }

    pub(in crate::app) fn dataset_key(self) -> ReadSignal<Option<CatalogDatasetKey>> {
        self.dataset_key.read_only()
    }

    /// Changes whenever the active dataset's owner is replaced; workspace components that
    /// capture per-owner stores must remount on it even when the catalogue key is unchanged.
    pub(in crate::app) fn owner_generation(self) -> ReadSignal<u64> {
        self.owner_generation.read_only()
    }

    pub(in crate::app) fn open_datasets(self) -> ReadSignal<Vec<CatalogDatasetKey>> {
        self.open_datasets.read_only()
    }

    pub(in crate::app) fn auth_session(self) -> ReadSignal<Option<AuthSession>> {
        self.auth_session.read_only()
    }

    pub(in crate::app) fn auth_checked(self) -> ReadSignal<bool> {
        self.auth_checked.read_only()
    }

    pub(super) fn origin_signal(self) -> ReadSignal<String> {
        self.origin.read_only()
    }

    pub(super) fn dataset_signal(self) -> ReadSignal<Option<String>> {
        self.dataset.read_only()
    }

    pub(super) fn catalog_signal(self) -> ReadSignal<CatalogStore> {
        self.catalog.read_only()
    }

    pub(super) fn dispatch(self, command: SessionIdentityCommand) {
        match command {
            SessionIdentityCommand::ConnectionChanged(origin) => self.origin.set(origin),
            SessionIdentityCommand::AuthenticationStarted => {
                self.auth_session.set(None);
                self.auth_checked.set(false);
            }
            SessionIdentityCommand::AuthenticationChecked => self.auth_checked.set(true),
            SessionIdentityCommand::AuthenticationResolved(auth) => {
                self.auth_session.set(Some(auth));
                self.auth_checked.set(true);
            }
            SessionIdentityCommand::AuthorityCleared => {
                self.auth_session.set(None);
                self.clear_workspace();
            }
            SessionIdentityCommand::WorkspaceCleared => self.clear_workspace(),
            SessionIdentityCommand::CatalogCleared => self.catalog.update(CatalogStore::clear),
            SessionIdentityCommand::CatalogHydrationStarted => self
                .catalog
                .update(|catalog| catalog.hydration_in_flight = true),
            SessionIdentityCommand::CatalogHydrationFailed => self
                .catalog
                .update(|catalog| catalog.hydration_in_flight = false),
            SessionIdentityCommand::CatalogLoaded(list) => {
                self.catalog.update(|catalog| catalog.apply_list(list));
            }
            SessionIdentityCommand::PlatesLoaded(plates) => {
                self.catalog.update(|catalog| catalog.plates = plates);
            }
            SessionIdentityCommand::ActiveOwnerReplaced => {
                self.owner_generation.update(|generation| *generation += 1);
            }
            SessionIdentityCommand::DatasetLocatorsChanged(locators) => {
                self.dataset_locators.set(locators);
            }
            SessionIdentityCommand::OpenDatasetsChanged(datasets) => {
                self.open_datasets.set(datasets);
            }
            SessionIdentityCommand::DatasetActivated {
                route_name,
                key,
                open_datasets,
            } => batch(move || {
                self.open_datasets.set(open_datasets);
                self.dataset.set(Some(route_name));
                self.dataset_key.set(Some(key));
            }),
            SessionIdentityCommand::ActiveDatasetChanged { route_name, key } => {
                batch(move || {
                    self.dataset.set(Some(route_name));
                    self.dataset_key.set(Some(key));
                });
            }
            SessionIdentityCommand::ActiveRouteChanged(route_name) => {
                self.dataset.set(Some(route_name));
            }
            SessionIdentityCommand::ActiveDatasetCleared => {
                batch(move || {
                    self.dataset.set(None);
                    self.dataset_key.set(None);
                });
            }
        }
    }

    fn clear_workspace(self) {
        self.open_datasets.set(Vec::new());
        self.dataset_locators.set(Vec::new());
        self.catalog.update(CatalogStore::clear);
        self.dataset.set(None);
        self.dataset_key.set(None);
    }
}
