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
use newvolim_protocol::{NoParameters, MovieLayerState, MovieLayerKind};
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
    source_rows: StoredValue<Vec<Annotation>, LocalStorage>,
    scene_styles: StoredValue<Option<(WorkspaceRequestIdentity, Vec<MovieLayerState>)>, LocalStorage>,
    selection: RwSignal<Option<u64>>,
    advanced: RwSignal<bool>,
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
            source_rows: StoredValue::new_local(Vec::new()),
            scene_styles: StoredValue::new_local(None),
            selection: RwSignal::new(None),
            advanced: RwSignal::new(false),
        }
    }

    pub(in crate::app) fn snapshot_states(self) -> Vec<MovieLayerState> {
        let current=self.active_target.with_value(|owner|owner.as_ref().is_some_and(|owner|self.workspace_requests.accepts(owner)));
        let rows=if current {self.rows.get_untracked()} else {Vec::new()};
        if !rows.is_empty() {return rows.iter().filter_map(newvolim_scene::mesh_layer_state).collect();}
        self.current_styles()
    }

    fn current_styles(self) -> Vec<MovieLayerState> {
        self.scene_styles.with_value(|saved| saved.as_ref()
            .filter(|(owner,_)|self.workspace_requests.accepts(owner))
            .map(|(_,states)|states.clone()).unwrap_or_default())
    }

    pub(in crate::app) fn restore_states(self, states: &[MovieLayerState]) {
        let Some(owner)=self.workspace_requests.identity() else {return;};
        let states=states.iter().filter(|s|s.kind==MovieLayerKind::Mesh).cloned().collect::<Vec<_>>();
        self.scene_styles.set_value(Some((owner,states.clone())));
        let current=self.active_target.with_value(|owner|owner.as_ref().is_some_and(|owner|self.workspace_requests.accepts(owner)));
        let mut rows=if current {self.source_rows.get_value()} else {Vec::new()};
        for row in &mut rows {for state in &states {
            let _=newvolim_scene::apply_mesh_layer_state(row,state);
        }}
        self.rows.set(rows);
    }

    // Merge only acknowledged edit fields into this view's overrides. A style edit must not
    // resurrect another surface hidden by the saved view or discard unrelated view settings.
    fn admit_edit(self, id:u64, edit:&PhysicalObjectDisplayEdit) {
        let Some(owner)=self.workspace_requests.identity() else {return;};
        let mut states=self.snapshot_states();
        if let Some(state)=states.iter_mut().find(|s|s.stable_key==format!("mesh:primary:{id}")) {
            if let Some(v)=edit.visible {state.visible=v;}
            if let Some(v)=edit.opacity {state.opacity=v;}
            if let Some(style)=state.mesh_style.as_mut() {
                if let Some(v)=edit.color_srgb {style.color_srgb=v;}
                if let Some(v)=edit.color_override_srgb {style.color_override_srgb=Some(v);}
                if edit.reset_color==Some(true) {style.color_override_srgb=None;}
                if let Some(v)=edit.wireframe {style.wireframe=v;}
                if let Some(v)=edit.smooth_shading {style.smooth_shading=v;}
                if let Some(v)=edit.two_sided {style.two_sided=v;}
            }
        }
        self.scene_styles.set_value(Some((owner,states)));
    }

    pub(in crate::app) fn rows(self) -> ReadSignal<Vec<Annotation>> {
        self.rows.read_only()
    }

    pub(in crate::app) fn advanced(self) -> RwSignal<bool> {
        self.advanced
    }

    pub(in crate::app) fn selection(self) -> RwSignal<Option<u64>> {
        self.selection
    }

    pub(in crate::app) fn dispatch(self, command: SurfaceCommand) {
        match command {
            SurfaceCommand::Load => self.load(),
            SurfaceCommand::Edit { id, body } => {
                self.enqueue_mutation(SurfaceMutation::Edit { id, body })
            }
            SurfaceCommand::Delete { id } => self.enqueue_mutation(SurfaceMutation::Delete { id }),
        }
    }

    fn load(self) {
        self.rows.set(Vec::new());
        self.source_rows.set_value(Vec::new());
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
        let admitted_edit=match &mutation {SurfaceMutation::Edit{id,body}=>Some((*id,body.clone())),_=>None};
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
                    if let Some((id,body))=&admitted_edit {self.admit_edit(*id,body);}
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
        self.source_rows.set_value(document.annotations.clone());
        let mut annotations=document.annotations;
        let states=self.current_styles();
        for annotation in &mut annotations {for state in &states {
            let _=newvolim_scene::apply_mesh_layer_state(annotation,state);
        }}
        self.rows.set(annotations);
        self.shell.dispatch(SessionShellCommand::ErrorChanged(None));
        self.request_volume.run(());
    }
}

impl super::Session {
    /// Compose the surface application boundary without exposing request authority to the view.
    pub(in crate::app) fn surface_controller(self) -> SurfaceController {
        // Sidebar construction can precede creation of the dataset tab. Resolve its render
        // owner only after an authority-admitted response, rather than capturing the shell store.
        if let Some(controller) = self.surface_display.get_value() {
            return controller;
        }
        let controller = SurfaceController::new(
            self.workspace_requests,
            self.shell,
            Callback::new(move |_| {
                self.resources.render().apply(
                    crate::app::services::render_store::RenderCommand::VolumeRefreshRequested,
                );
                self.request_volume();
            }),
        );
        self.surface_display.set_value(Some(controller));
        controller
    }
}
