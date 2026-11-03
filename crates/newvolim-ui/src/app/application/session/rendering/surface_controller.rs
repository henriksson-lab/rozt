//! Authority-bound controller for physical mapped surfaces.
//! Part of the rendering feature boundary.
//!
//! The sidebar emits typed commands and renders the rows projection. Route construction,
//! transport, cancellation, stale-response admission, and volume refresh effects stay here.

use super::requests::WorkspaceRequestController;
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::http_client::{
    delete_route_abortable, get_route_abortable, patch_route_abortable,
};
use crate::session_shell::SessionShellCommand;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_api_contracts::endpoints::{
    DatasetObjectIdPath, DatasetPath, PhysicalObjectDisplayEdit, PhysicalObjectDocument,
    PhysicalObjectsDelete, PhysicalObjectsDisplay, PhysicalObjectsList,
};
use newvolim_protocol::NoParameters;
use newvolim_scene::Annotation;
use std::collections::VecDeque;

#[derive(Clone, Debug, Eq, PartialEq)]
enum SurfaceRequestKey {
    Edit { dataset: String, id: u64 },
    Delete { dataset: String, id: u64 },
}

enum SurfaceMutation {
    Edit {
        id: u64,
        body: PhysicalObjectDisplayEdit,
    },
    Delete {
        id: u64,
    },
}

#[derive(Default)]
struct SurfaceMutationQueue {
    pending: VecDeque<SurfaceMutation>,
    running: bool,
}

pub(in crate::app) enum SurfaceCommand {
    Load,
    Edit {
        id: u64,
        body: PhysicalObjectDisplayEdit,
    },
    Delete {
        id: u64,
    },
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct SurfaceController {
    workspace_requests: WorkspaceRequestController,
    shell: SessionShellController,
    request_volume: Callback<()>,
    load_requests: RequestAuthority<String>,
    mutation_requests: RequestAuthority<SurfaceRequestKey>,
    mutations: StoredValue<SurfaceMutationQueue, LocalStorage>,
    active_target: StoredValue<Option<WorkspaceRequestIdentity>, LocalStorage>,
    rows: RwSignal<Vec<Annotation>>,
}

impl SurfaceController {
    pub(in crate::app) fn new(
        workspace_requests: WorkspaceRequestController,
        shell: SessionShellController,
        request_volume: Callback<()>,
    ) -> Self {
        Self {
            workspace_requests,
            shell,
            request_volume,
            load_requests: RequestAuthority::new(),
            mutation_requests: RequestAuthority::new(),
            mutations: StoredValue::new_local(SurfaceMutationQueue::default()),
            active_target: StoredValue::new_local(None),
            rows: RwSignal::new(Vec::new()),
        }
    }

    pub(in crate::app) fn rows(self) -> ReadSignal<Vec<Annotation>> {
        self.rows.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: SurfaceCommand) {
        match command {
            SurfaceCommand::Load => self.load(),
            SurfaceCommand::Edit { id, body } => {
                self.enqueue_mutation(SurfaceMutation::Edit { id, body })
            }
            SurfaceCommand::Delete { id } => self.enqueue_mutation(SurfaceMutation::Delete { id }),
            SurfaceCommand::Retire => {
                self.load_requests.retire();
                self.retire_mutations();
                self.active_target.set_value(None);
                self.rows.set(Vec::new());
            }
        }
    }

    fn load(self) {
        self.rows.set(Vec::new());
        let Some(identity) = self.workspace_requests.identity() else {
            self.load_requests.retire();
            self.retire_mutations();
            self.active_target.set_value(None);
            return;
        };
        let dataset = identity.route_name.clone();
        let mut target_changed = false;
        self.active_target.update_value(|active| {
            target_changed = active.as_ref() != Some(&identity);
            *active = Some(identity.clone());
        });
        if target_changed {
            self.retire_mutations();
        }
        let ticket = match self.load_requests.issue(dataset.clone()) {
            Ok(ticket) => ticket,
            Err(_) => return,
        };
        let target = crate::transport::core::route_target::<PhysicalObjectsList>(
            &identity.origin,
            &DatasetPath { dataset },
            &NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.workspace_requests.accepts(&identity) || !self.load_requests.accepts(&ticket) {
                return;
            }
            match result {
                Ok(document) => self.apply(document),
                Err(_) => self.rows.set(Vec::new()),
            }
            self.load_requests.finish(&ticket);
        });
    }

    fn enqueue_mutation(self, mutation: SurfaceMutation) {
        self.mutations
            .update_value(|queue| queue.pending.push_back(mutation));
        self.start_next_mutation();
    }

    fn start_next_mutation(self) {
        let mut mutation = None;
        self.mutations.update_value(|queue| {
            if !queue.running {
                mutation = queue.pending.pop_front();
                queue.running = mutation.is_some();
            }
        });
        let Some(mutation) = mutation else {
            return;
        };
        let Some(identity) = self.workspace_requests.identity() else {
            self.retire_mutations();
            return;
        };
        let dataset = identity.route_name.clone();
        let key = match &mutation {
            SurfaceMutation::Edit { id, .. } => SurfaceRequestKey::Edit {
                dataset: dataset.clone(),
                id: *id,
            },
            SurfaceMutation::Delete { id } => SurfaceRequestKey::Delete {
                dataset: dataset.clone(),
                id: *id,
            },
        };
        let ticket = match self.mutation_requests.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.shell.fail(js_error(error));
                self.finish_mutation(false);
                return;
            }
        };
        spawn_local(async move {
            let result = match mutation {
                SurfaceMutation::Edit { id, body } => {
                    match crate::transport::core::route_target::<PhysicalObjectsDisplay>(
                        &identity.origin,
                        &DatasetObjectIdPath { dataset, id },
                        &NoParameters {},
                    ) {
                        Ok(target) => patch_route_abortable(&target, &body, ticket.signal()).await,
                        Err(error) => Err(error.into()),
                    }
                }
                SurfaceMutation::Delete { id } => {
                    match crate::transport::core::route_target::<PhysicalObjectsDelete>(
                        &identity.origin,
                        &DatasetObjectIdPath { dataset, id },
                        &NoParameters {},
                    ) {
                        Ok(target) => delete_route_abortable(&target, ticket.signal()).await,
                        Err(error) => Err(error.into()),
                    }
                }
            };
            if !self.workspace_requests.accepts(&identity)
                || !self.mutation_requests.accepts(&ticket)
            {
                return;
            }
            self.mutation_requests.finish(&ticket);
            match result {
                Ok(document) => {
                    self.apply(document);
                    self.finish_mutation(false);
                }
                Err(error) => {
                    self.shell.fail(error.to_string());
                    self.finish_mutation(true);
                }
            }
        });
    }

    fn finish_mutation(self, refresh_when_drained: bool) {
        let mut has_pending = false;
        self.mutations.update_value(|queue| {
            queue.running = false;
            has_pending = !queue.pending.is_empty();
        });
        if has_pending {
            self.start_next_mutation();
        } else if refresh_when_drained {
            self.load();
        }
    }

    fn retire_mutations(self) {
        self.mutation_requests.retire();
        self.mutations.update_value(|queue| {
            queue.pending.clear();
            queue.running = false;
        });
    }

    fn apply(self, document: PhysicalObjectDocument) {
        self.rows.set(document.annotations);
        self.shell.dispatch(SessionShellCommand::ErrorChanged(None));
        self.request_volume.run(());
    }
}

impl super::Session {
    /// Compose the surface application boundary without exposing request authority to the view.
    pub(in crate::app) fn surface_controller(self) -> SurfaceController {
        let render = self.resources.render();
        SurfaceController::new(
            self.workspace_requests,
            self.shell,
            Callback::new(move |_| {
                render.apply(
                    crate::app::services::render_store::RenderCommand::VolumeRefreshRequested,
                )
            }),
        )
    }
}
