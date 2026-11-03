//! Authority-bound controller for front-page catalog requests.
//! Part of the catalog feature boundary.

use super::identity_store::SessionIdentityStore;
use super::requests::SessionRequestAuthority;
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::catalog_persistence::save_catalog_expanded_paths;
use crate::app::core::job_support::job_dataset_inputs;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::core::route_store::RouteCommand;
use crate::app::core::route_store::RouteStore;
use crate::app::services::catalog_view_store::CatalogViewCommand;
use crate::app::services::catalog_view_store::CatalogViewStore;
use crate::app::services::http_client::{get_route_abortable, post_route};
use crate::app::services::job_store::JobStore;
use crate::catalog_choices::{catalog_job_definition, job_kind_for_definition};
use crate::session_shell::SessionShellCommand;
use crate::workspace_route::{open_jobs_launch_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    CatalogCreateDirectoryRequest, CatalogMoveDatasetsRequest, CompatibleJobDefinitionsRequest,
    CreateJobLaunchDraftRequest, JobDefinitionContractSummary,
};

#[derive(Clone, Debug, Eq, PartialEq)]
enum OrganizeKey {
    CreateDirectory {
        source: String,
        path: Vec<String>,
    },
    MoveDatasets {
        source: String,
        datasets: Vec<String>,
    },
}

pub(in crate::app) enum CatalogRequestCommand {
    LoadDirectories {
        source: Option<String>,
    },
    LoadCompatibleJobs {
        dataset_ids: Vec<String>,
    },
    ClearCompatibleJobs,
    CreateLaunchDraft {
        request: CreateJobLaunchDraftRequest,
    },
    CreateDirectory {
        source: String,
        parent: Vec<String>,
        name: String,
    },
    MoveDatasets {
        source: String,
        datasets: Vec<String>,
        destination: Vec<String>,
    },
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct CatalogRequestController {
    identity: SessionIdentityStore,
    session_requests: SessionRequestAuthority,
    catalog_view: CatalogViewStore,
    job_store: JobStore,
    route: RouteStore,
    shell: SessionShellController,
    apply_dataset_list: Callback<newvolim_protocol::DatasetList>,
    refresh_jobs: Callback<()>,
    directory_request: RequestAuthority<String>,
    compatibility_request: RequestAuthority<Vec<String>>,
    launch_request: RequestAuthority<String>,
    organize_request: RequestAuthority<OrganizeKey>,
    compatible_jobs: RwSignal<Vec<JobDefinitionContractSummary>>,
    compatible_jobs_loading: RwSignal<bool>,
    launch_status: RwSignal<Option<String>>,
    organizing: RwSignal<bool>,
    directory_created_revision: RwSignal<u64>,
    datasets_moved_revision: RwSignal<u64>,
}

impl CatalogRequestController {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn new(
        identity: SessionIdentityStore,
        session_requests: SessionRequestAuthority,
        catalog_view: CatalogViewStore,
        job_store: JobStore,
        route: RouteStore,
        shell: SessionShellController,
        apply_dataset_list: Callback<newvolim_protocol::DatasetList>,
        refresh_jobs: Callback<()>,
    ) -> Self {
        Self {
            identity,
            session_requests,
            catalog_view,
            job_store,
            route,
            shell,
            apply_dataset_list,
            refresh_jobs,
            directory_request: RequestAuthority::new(),
            compatibility_request: RequestAuthority::new(),
            launch_request: RequestAuthority::new(),
            organize_request: RequestAuthority::new(),
            compatible_jobs: RwSignal::new(Vec::new()),
            compatible_jobs_loading: RwSignal::new(false),
            launch_status: RwSignal::new(None),
            organizing: RwSignal::new(false),
            directory_created_revision: RwSignal::new(0),
            datasets_moved_revision: RwSignal::new(0),
        }
    }

    pub(in crate::app) fn compatible_jobs(self) -> ReadSignal<Vec<JobDefinitionContractSummary>> {
        self.compatible_jobs.read_only()
    }

    pub(in crate::app) fn compatible_jobs_loading(self) -> ReadSignal<bool> {
        self.compatible_jobs_loading.read_only()
    }

    pub(in crate::app) fn launch_status(self) -> ReadSignal<Option<String>> {
        self.launch_status.read_only()
    }

    pub(in crate::app) fn organizing(self) -> ReadSignal<bool> {
        self.organizing.read_only()
    }

    pub(in crate::app) fn directory_created_revision(self) -> ReadSignal<u64> {
        self.directory_created_revision.read_only()
    }

    pub(in crate::app) fn datasets_moved_revision(self) -> ReadSignal<u64> {
        self.datasets_moved_revision.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: CatalogRequestCommand) {
        match command {
            CatalogRequestCommand::LoadDirectories { source } => self.load_directories(source),
            CatalogRequestCommand::LoadCompatibleJobs { dataset_ids } => {
                self.load_compatible_jobs(dataset_ids)
            }
            CatalogRequestCommand::ClearCompatibleJobs => self.clear_compatible_jobs(),
            CatalogRequestCommand::CreateLaunchDraft { request } => {
                self.create_launch_draft(request)
            }
            CatalogRequestCommand::CreateDirectory {
                source,
                parent,
                name,
            } => self.create_directory(source, parent, name),
            CatalogRequestCommand::MoveDatasets {
                source,
                datasets,
                destination,
            } => self.move_datasets(source, datasets, destination),
            CatalogRequestCommand::Retire => self.retire(),
        }
    }

    fn load_directories(self, source: Option<String>) {
        self.catalog_view
            .apply(CatalogViewCommand::DirectoriesCleared);
        let Some(source) = source else {
            self.directory_request.retire();
            self.catalog_view
                .apply(CatalogViewCommand::DirectoriesLoadingFinished);
            return;
        };
        let can_organize = self
            .identity
            .catalog()
            .get_untracked()
            .sources
            .into_iter()
            .find(|catalog| catalog.id == source)
            .is_some_and(|catalog| catalog.capabilities.organize);
        if !can_organize {
            self.directory_request.retire();
            self.catalog_view
                .apply(CatalogViewCommand::DirectoriesLoadingFinished);
            return;
        }
        self.catalog_view
            .apply(CatalogViewCommand::DirectoriesLoading);
        let origin = self.identity.origin().get_untracked();
        let connection = self.session_requests.connection_generation();
        let ticket = match self.directory_request.issue(source.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.catalog_view
                    .apply(CatalogViewCommand::DirectoriesLoadingFinished);
                self.shell.fail(js_error(error));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CatalogDirectories,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CatalogSourcePath { source },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin) || !self.directory_request.accepts(&ticket) {
                return;
            }
            match result {
                Ok(list) => self
                    .catalog_view
                    .apply(CatalogViewCommand::DirectoriesLoaded(list.directories)),
                Err(error) => {
                    self.shell.fail(error.to_string());
                    self.catalog_view
                        .apply(CatalogViewCommand::DirectoriesLoadingFinished);
                }
            }
            self.directory_request.finish(&ticket);
        });
    }

    fn load_compatible_jobs(self, dataset_ids: Vec<String>) {
        self.compatible_jobs.set(Vec::new());
        self.launch_status.set(None);
        if dataset_ids.is_empty()
            || self
                .identity
                .auth_session()
                .get_untracked()
                .is_some_and(|auth| auth.readonly)
        {
            self.clear_compatible_jobs();
            return;
        }
        self.compatible_jobs_loading.set(true);
        let origin = self.identity.origin().get_untracked();
        let connection = self.session_requests.connection_generation();
        let ticket = match self.compatibility_request.issue(dataset_ids.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.compatible_jobs_loading.set(false);
                self.launch_status.set(Some(js_error(error)));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CompatibleJobDefinitionsRoute,
        >(
            &origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        );
        let request = CompatibleJobDefinitionsRequest {
            inputs: job_dataset_inputs("", &dataset_ids),
        };
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin) || !self.compatibility_request.accepts(&ticket) {
                return;
            }
            let compatible = result
                .map(|response| {
                    response
                        .definitions
                        .into_iter()
                        .filter(|candidate| {
                            candidate.compatible
                                && candidate.definition.catalog_advertised
                                && catalog_job_definition(&candidate.definition.id.0)
                        })
                        .map(|candidate| candidate.definition)
                        .collect()
                })
                .unwrap_or_default();
            self.compatible_jobs.set(compatible);
            self.compatible_jobs_loading.set(false);
            self.compatibility_request.finish(&ticket);
        });
    }

    fn clear_compatible_jobs(self) {
        self.compatibility_request.retire();
        self.compatible_jobs.set(Vec::new());
        self.compatible_jobs_loading.set(false);
        self.launch_status.set(None);
    }

    fn create_launch_draft(self, request: CreateJobLaunchDraftRequest) {
        self.launch_status.set(Some("Preparing job…".into()));
        let origin = self.identity.origin().get_untracked();
        let connection = self.session_requests.connection_generation();
        let ticket = match self.launch_request.issue(request.definition_id.0.clone()) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.launch_status.set(Some(js_error(error)));
                return;
            }
        };
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CreateJobLaunchDraft,
        >(
            &origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin) || !self.launch_request.accepts(&ticket) {
                return;
            }
            match result {
                Ok(draft) => {
                    if let Some(kind) = job_kind_for_definition(&draft.definition_id.0) {
                        self.job_store.presentation().select_form(kind);
                        self.job_store.clear_selection();
                        open_jobs_launch_url(&draft.id.0);
                        self.route
                            .apply(RouteCommand::PageOpened(WorkspacePage::Jobs));
                        self.refresh_jobs.run(());
                    } else {
                        self.launch_status
                            .set(Some("This job does not have a Jobs-page form.".into()));
                    }
                }
                Err(error) => self.launch_status.set(Some(error.to_string())),
            }
            self.launch_request.finish(&ticket);
        });
    }

    fn create_directory(self, source: String, parent: Vec<String>, name: String) {
        let mut path = parent.clone();
        path.push(name.clone());
        let key = OrganizeKey::CreateDirectory {
            source: source.clone(),
            path: path.clone(),
        };
        let ticket = match self.organize_request.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                return;
            }
        };
        self.organizing.set(true);
        self.shell.dispatch(SessionShellCommand::ErrorChanged(None));
        let origin = self.identity.origin().get_untracked();
        let connection = self.session_requests.connection_generation();
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CatalogCreateDirectory,
        >(
            &origin,
            &newvolim_protocol::NoParameters {},
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => {
                    post_route(
                        &target,
                        &CatalogCreateDirectoryRequest {
                            source_id: source.clone(),
                            parent,
                            name: name.clone(),
                        },
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin) || !self.organize_request.accepts(&ticket) {
                return;
            }
            match result {
                Ok(list) => {
                    self.catalog_view
                        .apply(CatalogViewCommand::DirectoriesLoaded(list.directories));
                    self.catalog_view
                        .apply(CatalogViewCommand::AncestorsExpanded {
                            source,
                            path: path.join("/"),
                        });
                    save_catalog_expanded_paths(&self.catalog_view.expanded_paths.get_untracked());
                    self.shell
                        .dispatch(SessionShellCommand::StatusChanged(format!(
                            "Created folder {name}"
                        )));
                    self.directory_created_revision
                        .update(|revision| *revision = revision.wrapping_add(1).max(1));
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
            self.organizing.set(false);
            self.organize_request.finish(&ticket);
        });
    }

    fn move_datasets(self, source: String, datasets: Vec<String>, destination: Vec<String>) {
        let ticket = match self.organize_request.issue(OrganizeKey::MoveDatasets {
            source: source.clone(),
            datasets: datasets.clone(),
        }) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                return;
            }
        };
        self.organizing.set(true);
        self.shell.dispatch(SessionShellCommand::ErrorChanged(None));
        self.shell
            .dispatch(SessionShellCommand::StatusChanged(format!(
                "Moving {} image{}…",
                datasets.len(),
                if datasets.len() == 1 { "" } else { "s" }
            )));
        let origin = self.identity.origin().get_untracked();
        let connection = self.session_requests.connection_generation();
        let target =
            crate::transport::core::route_target::<newvolim_api_contracts::endpoints::CatalogMove>(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
        spawn_local(async move {
            let result = match target {
                Ok(target) => {
                    post_route(
                        &target,
                        &CatalogMoveDatasetsRequest {
                            source_id: source.clone(),
                            datasets,
                            destination,
                        },
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            };
            if !self.accepts(connection, &origin) || !self.organize_request.accepts(&ticket) {
                return;
            }
            match result {
                Ok(list) => {
                    self.apply_dataset_list.run(list);
                    self.catalog_view
                        .apply(CatalogViewCommand::SelectionCleared);
                    self.shell
                        .dispatch(SessionShellCommand::StatusChanged("Images moved".into()));
                    self.datasets_moved_revision
                        .update(|revision| *revision = revision.wrapping_add(1).max(1));
                    self.refresh_directories(&origin, connection, &source, &ticket)
                        .await;
                }
                Err(error) => self.shell.fail(error.to_string()),
            }
            if self.accepts(connection, &origin) && self.organize_request.accepts(&ticket) {
                self.organizing.set(false);
                self.organize_request.finish(&ticket);
            }
        });
    }

    async fn refresh_directories(
        self,
        origin: &str,
        connection: u64,
        source: &str,
        ticket: &crate::app::core::request_authority::RequestTicket<OrganizeKey>,
    ) {
        let Ok(target) = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CatalogDirectories,
        >(
            origin,
            &newvolim_api_contracts::endpoints::CatalogSourcePath {
                source: source.to_owned(),
            },
            &newvolim_protocol::NoParameters {},
        ) else {
            return;
        };
        if let Ok(list) = get_route_abortable(&target, ticket.signal()).await {
            if self.accepts(connection, origin) && self.organize_request.accepts(ticket) {
                self.catalog_view
                    .apply(CatalogViewCommand::DirectoriesLoaded(list.directories));
            }
        }
    }

    fn accepts(self, generation: u64, origin: &str) -> bool {
        self.session_requests.accepts_connection(generation)
            && self.identity.origin().get_untracked() == origin
    }

    fn retire(self) {
        self.directory_request.retire();
        self.compatibility_request.retire();
        self.launch_request.retire();
        self.organize_request.retire();
        self.compatible_jobs_loading.set(false);
        self.organizing.set(false);
    }
}
