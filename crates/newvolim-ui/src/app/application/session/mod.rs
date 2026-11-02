//! Composition owner for one browser user session.

#[cfg(feature = "ui-page-analysis")]
pub(in crate::app) mod analysis_inspector_controller;
mod annotation_controller;
mod annotation_editors;
mod annotation_mutation_controller;
mod annotation_placement;
mod annotations;
mod capabilities;
pub(in crate::app) mod catalog_controller;
mod feature_manifest_controller;
mod gating;
mod instance_annotations;
pub(in crate::app) mod instance_overlays;
mod job_controller;
mod jobs;
mod label_inspection_controller;
mod labels;
mod layer_loader;
mod lifecycle;
mod measurements;
pub(in crate::app) mod metadata_controller;
mod movie_playback_controller;
mod movies;
mod object_interaction_controller;
mod object_query_controller;
#[cfg(feature = "ui-page-plates")]
pub(in crate::app) mod plate_statistics_controller;
mod proofread;
mod proofread_controller;
pub(in crate::app) mod raw_plane_controller;
mod render;
mod render_lifecycle;
mod requests;
mod resources;
mod review_controller;
#[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
mod sam;
mod scene;
mod segment_map_controller;
mod segmentation_trash_controller;
mod shell_controller;
pub(in crate::app) mod surface_controller;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
mod tracking;
#[cfg(feature = "ui-pane-tracking")]
pub(in crate::app) mod tracking_panel_controller;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
mod tracking_request_controller;
#[cfg(feature = "ui-ribbon-vessel")]
mod vessel_tracing;

use crate::app::core::camera::rotate_xyz;
use crate::app::core::catalog_persistence::save_open_datasets;
use crate::app::core::render_policy::{
    INTERACTION_SCALE_RANGE, MIN_VOLUME_ZOOM, fit_size_to_aspect, nearest_interaction_scale_bucket,
    scaled_preview_size,
};
use crate::app::core::route_store::{RouteCommand, RouteStore};
use crate::app::services::browser_geometry::{css_display_size, physical_size};
use crate::app::services::dataset_tab_session;
use crate::app::services::dataset_tab_session::DatasetRuntimeCommand;
use crate::app::services::http_client::*;
use crate::app::services::image_view::PendingImageView;
use crate::app::services::job_store::JobStore;
use crate::app::services::{
    analysis_store::AnalysisDomainStore,
    annotation_store::AnnotationDomainStore,
    catalog_view_store::CatalogViewStore,
    dataset_workspace::{DatasetWorkspace, VolumeChannelMode},
    feature_store::{FeatureCommand, FeatureDomainCommand, FeatureDomainStore, FeatureEffects},
    job_store::PyramidJobView,
    measurement_store::{MeasurementCommand, MeasurementDomainStore},
    placement_store::PlacementDomainStore,
    plate_store::PlateDomainStore,
    presentation_store::{PresentationCommand, PresentationDomainStore},
    render_store::{RenderCommand, RenderStore, VolumeInteractionProfile, VolumeRequestStart},
    segmentation_store::{SegmentationCommand, SegmentationDomainStore},
};
use crate::catalog::CatalogStore;
use crate::dataset_workspace::DatasetCommand;
use crate::navigation::{VoxelFocus, VoxelIndex};
use crate::plane_mapping::{drag_orientation, normalized_focus_xyz, roll_orientation};
use crate::scene_requests::SceneMutation;
use crate::session_shell::SessionShellState;
use crate::tracking_state::SeriesMode;
use crate::transport::render::api_origin;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::workspace_presentation::{Renderer, ViewMode};
use crate::workspace_route::{WorkspacePage, WorkspaceRoute, update_workspace_url};
use capabilities::{AnalysisActions, PlateActions, SamCapability, TrackingCapability};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    AuthSession, BinaryRenderVolume, BinaryRetireVolumeScene, BinarySetVolumeScene,
    BuildPyramidJob, ChannelEdit, ChannelStateInput, FrameSocketBinaryCommand,
    ImageInstanceAddRequest, ImageInstanceOrderEdit, JobLifecycleState, JobOutputTarget,
    TimeSelectionPolicy, VolumeScene,
};
use requests::{SessionRequestAuthority, WorkspaceRequestController};
use resources::SessionResources;

/// Everything the page knows, as signals; `Copy` so every component and closure can hold it.
#[derive(Clone, Copy)]
pub(in crate::app) struct Session {
    /// Feature workflows with their own request authority are addressed explicitly rather than
    /// reached through a Session `Deref` compatibility projection.
    pub(in crate::app) analysis_actions: AnalysisActions,
    pub(in crate::app) plate_actions: PlateActions,
    #[cfg(not(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam")))]
    sam_capability: SamCapability,
    #[cfg(not(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    )))]
    tracking_capability: TrackingCapability,
    /// Active-tab scientific state is owned by domain stores. Components address these owners
    /// directly; the composition root does not mirror their projections as compatibility fields.
    pub(in crate::app) analysis: AnalysisDomainStore,
    pub(in crate::app) origin: RwSignal<String>,
    pub(in crate::app) origin_entry: RwSignal<String>,
    /// Legacy route locators offered to job forms. They are never used as catalogue identity.
    pub(in crate::app) dataset_locators: RwSignal<Vec<String>>,
    /// Authoritative catalog ownership and tree expansion state. DOM components consume pure
    /// projections rather than independently rebuilding directory and overlay relationships.
    pub(in crate::app) catalog: RwSignal<CatalogStore>,
    /// Catalog-page state survives route changes and consumes the same authoritative catalog.
    pub(in crate::app) catalog_view: CatalogViewStore,
    /// Current route locator, retained for canonical browser URL construction only.
    pub(in crate::app) dataset: RwSignal<Option<String>>,
    /// Stable catalogue identity for the current route and all open tabs.
    pub(in crate::app) dataset_key: RwSignal<Option<crate::catalog::CatalogDatasetKey>>,
    pub(in crate::app) open_datasets: RwSignal<Vec<crate::catalog::CatalogDatasetKey>>,
    /// Live per-tab owners. The legacy snapshot store remains only while domain call sites are
    /// migrated; new request scopes are always attached to these owners.
    pub(in crate::app) resources: SessionResources,
    pub(in crate::app) route: RouteStore,
    pub(in crate::app) auth_session: RwSignal<Option<AuthSession>>,
    pub(in crate::app) auth_checked: RwSignal<bool>,
    /// Monotonic connection/auth/catalog epochs. Features receive this narrow authority instead
    /// of raw generation signal writers.
    requests: SessionRequestAuthority,
    pub(in crate::app) workspace_requests: WorkspaceRequestController,
    pub(in crate::app) gates: gating::GateController,
    feature_manifest: feature_manifest_controller::FeatureManifestController,
    reviews: review_controller::ReviewController,
    object_interactions: object_interaction_controller::ObjectInteractionController,
    object_queries: object_query_controller::ObjectQueryController,
    label_inspection: label_inspection_controller::LabelInspectionController,
    segmentation_trash: segmentation_trash_controller::SegmentationTrashController,
    pub(in crate::app) render_lifecycle: render_lifecycle::RenderLifecycleController,
    pub(in crate::app) annotations: annotation_controller::AnnotationController,
    annotation_mutations: annotation_mutation_controller::AnnotationMutationController,
    segment_maps: segment_map_controller::SegmentMapController,
    instance_overlay_render: instance_overlays::InstanceOverlayRenderController,
    pub(in crate::app) proofread: proofread_controller::ProofreadController,
    movie_playback: movie_playback_controller::MoviePlaybackController,
    #[cfg(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    ))]
    tracking_requests: tracking_request_controller::TrackingRequestController,
    pub(in crate::app) shell: shell_controller::SessionShellController,
    pub(in crate::app) job_store: JobStore,
    /// A dataset may publish a bookmark named `Default view` as its canonical multi-image
    /// presentation. Apply it only on a genuinely fresh open; cached tabs and explicit shared
    /// links always take precedence.
    pub(in crate::app) next_pane_id: StoredValue<u8>,
    pub(in crate::app) pending_image_view: StoredValue<Option<PendingImageView>>,

    /// Plate workspace state and request identity share one lifecycle owner.
    pub(in crate::app) plate: PlateDomainStore,
    /// False until the first dataset response has selected its final 2D or 3D layout and the
    /// browser has had a frame to apply it.
    /// Explicit navigation lifecycle. Dataset metadata may provide a shape before any view has
    /// chosen a focus, so shape availability cannot stand in for initialized navigation.
    /// Bumped on window resize so pane geometry recomputes.
    /// Read-only shell projections. All mutation is routed through `shell` commands.
    pub(in crate::app) layout_tick: ReadSignal<u32>,
    pub(in crate::app) status: ReadSignal<String>,
    pub(in crate::app) error: ReadSignal<Option<String>>,
    /// A sticky note in the status line (why the renderer fell back), cleared on the next
    /// renderer or view change.
    pub(in crate::app) notice: ReadSignal<Option<String>>,
    /// Why no renderer can draw this dataset in 3D (its chunks exceed a GPU page at every
    /// level), shown in the volume pane instead of a frame. No 3D request is sent while set.
    pub(in crate::app) panel_open: RwSignal<bool>,
    pub(in crate::app) busy: ReadSignal<bool>,
}

/// Presentation-shell commands are the only write boundary exposed to Leptos views. Scientific
/// state uses its domain stores; these commands cover only shell text/disclosure/input state.
pub(in crate::app) use crate::session_shell::SessionShellCommand as SessionUiCommand;

impl Session {
    pub(in crate::app) fn begin_catalog_refresh_request(self) -> u64 {
        self.requests.begin_catalog()
    }

    pub(in crate::app) fn catalog_refresh_request_is_current(self, generation: u64) -> bool {
        self.requests.accepts_catalog(generation)
    }

    pub(in crate::app) fn request_authority(self) -> SessionRequestAuthority {
        self.requests
    }

    pub(in crate::app) fn dispatch_ui(self, command: SessionUiCommand) {
        let before = SessionShellState {
            panel_open: self.panel_open.get_untracked(),
            layout_revision: self.layout_tick.get_untracked(),
            origin_entry: self.origin_entry.get_untracked(),
            status: self.status.get_untracked(),
            error: self.error.get_untracked(),
            notice: self.notice.get_untracked(),
            busy: self.busy.get_untracked(),
        };
        let mut state = before.clone();
        state.apply(command);
        if state.panel_open != before.panel_open {
            self.panel_open.set(state.panel_open);
        }
        if state.layout_revision != before.layout_revision {
            self.shell.layout_changed();
        }
        if state.origin_entry != before.origin_entry {
            self.origin_entry.set(state.origin_entry);
        }
        if state.status != before.status {
            self.shell.status(state.status);
        }
        if state.error != before.error {
            self.shell.error(state.error);
        }
        if state.notice != before.notice {
            self.shell.notice(state.notice);
        }
        if state.busy != before.busy {
            self.shell.busy(state.busy);
        }
    }

    pub(in crate::app) fn set_ui_status(self, status: impl Into<String>) {
        self.dispatch_ui(SessionUiCommand::StatusChanged(status.into()));
    }

    pub(in crate::app) fn clear_ui_error(self) {
        self.dispatch_ui(SessionUiCommand::ErrorChanged(None));
    }

    pub(in crate::app) fn mark_layout_changed(self) {
        self.dispatch_ui(SessionUiCommand::LayoutChanged);
    }
    pub(in crate::app) fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.requests.accepts_connection(generation) && self.origin.get_untracked() == origin
    }

    pub(in crate::app) fn confirm_discard_all_dirty(self, message: &str) -> bool {
        !self.resources.any_dirty_annotations()
            || window().confirm_with_message(message).unwrap_or(false)
    }

    /// Resolve the API origin from the entry box (or the page's own origin) and list datasets.
    pub fn connect(self) {
        let location = window().location();
        let protocol = location.protocol().unwrap_or_default();
        let page_origin = location.origin().unwrap_or_default();
        let origin = match api_origin(&protocol, &page_origin, &self.origin_entry.get_untracked()) {
            Ok(origin) => origin,
            Err(message) => return self.fail(message.to_string()),
        };
        let previous_origin = self.origin.get_untracked();
        let authority_changed = !previous_origin.is_empty() && previous_origin != origin;
        if authority_changed {
            if !self.confirm_discard_all_dirty(
                "Unsaved annotations exist in one or more dataset tabs. Disconnect and discard them?",
            ) {
                return;
            }
            self.close_inner(true);
            self.resources.clear_tabs();
            self.pending_image_view.set_value(None);
            self.open_datasets.set(Vec::new());
            self.resources.render().reset_authority();
            self.auth_session.set(None);
            self.resources
                .segmentation()
                .apply(SegmentationCommand::ModelsLoaded(Vec::new()));
            self.resources
                .segmentation()
                .apply(SegmentationCommand::ModelSelected(None));
        }
        self.job_store.reset_authority(authority_changed);
        let connection_generation = self.requests.begin_connection();
        // A reconnect is a new authority epoch even when its URL is unchanged.  Retire the old
        // render client and revoke every dataset request before installing credentials for the
        // replacement connection.
        self.resources.rotate_connection_epoch();
        self.analysis.retire_requests();
        self.origin.set(origin.clone());
        self.shell.clear_error();
        self.auth_checked.set(false);
        self.shell.status(format!("Connecting to {origin}…"));
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let auth_target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AuthSessionRoute,
            >(&origin, &empty, &empty);
            let auth_result = match auth_target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            let auth = match auth_result {
                Ok(auth) if self.accepts_connection(connection_generation, &origin) => auth,
                Ok(_) => return,
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.auth_checked.set(true);
                    return self.fail(message.to_string());
                }
                Err(_) => return,
            };
            crate::transport::render::install_view_scope(&auth.view_session);
            crate::transport::render::install_render_client(auth.render_client);
            self.resources.install_render_client(auth.render_client);
            self.auth_session.set(Some(auth.clone()));
            self.auth_checked.set(true);
            if auth.required && !auth.authenticated {
                self.shell.status("Login required");
                return;
            }
            self.open_jobs_socket();
            let models_result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::ModelsList,
                >(&origin, &empty, &empty)?;
                get_route(&target).await
            }
            .await;
            match models_result {
                Ok(models) if self.accepts_connection(connection_generation, &origin) => {
                    let selected = self
                        .resources
                        .segmentation()
                        .model_revision_id()
                        .get_untracked();
                    if !selected
                        .as_ref()
                        .is_some_and(|id| models.iter().any(|model| &model.revision_id == id))
                    {
                        // The server catalog is sorted for stable presentation, not by runtime
                        // cost. In particular, Base+ sorts before Small and Tiny. Pick the
                        // responsive interactive model deliberately instead of making catalog
                        // ordering an accidental performance policy.
                        let default = models
                            .iter()
                            .find(|model| model.model_id == "sam2.1-hiera-tiny")
                            .or_else(|| models.first())
                            .map(|model| model.revision_id.clone());
                        self.resources
                            .segmentation()
                            .apply(SegmentationCommand::ModelSelected(default));
                    }
                    self.resources
                        .segmentation()
                        .apply(SegmentationCommand::ModelsLoaded(models));
                }
                Ok(_) => return,
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.resources
                        .segmentation()
                        .apply(SegmentationCommand::ModelsLoaded(Vec::new()));
                    self.resources
                        .segmentation()
                        .apply(SegmentationCommand::ModelSelected(None));
                    self.fail(message.to_string());
                    return;
                }
                Err(_) => return,
            }
            self.shell.status(format!("Listing datasets at {origin}…"));
            let datasets = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ListDatasets,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            match datasets {
                Ok(list) if self.accepts_connection(connection_generation, &origin) => {
                    self.shell
                        .status(format!("{} datasets at {origin}", list.entries.len()));
                    let wanted_route =
                        WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
                    self.route.restore(wanted_route.clone());
                    self.apply_dataset_list(list);
                    if let Some(token) = wanted_route.shared_view.clone() {
                        self.shell.status("Opening shared view…");
                        let shared = match crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::SharedViewsGet,
                        >(
                            &origin,
                            &newvolim_api_contracts::endpoints::TokenPath {
                                token: token.clone(),
                            },
                            &empty,
                        ) {
                            Ok(target) => get_route(&target).await,
                            Err(error) => Err(error.into()),
                        };
                        match shared {
                            Ok(shared)
                                if self.accepts_connection(connection_generation, &origin) =>
                            {
                                let dataset_key = self.catalog.with_untracked(|catalog| {
                                    catalog.key_for_route(&shared.dataset_id)
                                });
                                if let Some(dataset_key) = dataset_key {
                                    self.resources
                                        .presentation()
                                        .apply(PresentationCommand::SharedViewStaged(Some(shared)));
                                    self.open(dataset_key.route_token());
                                } else {
                                    self.fail(
                                        "The shared view's dataset is not configured on this server",
                                    );
                                }
                            }
                            Ok(_) => return,
                            Err(message)
                                if self.accepts_connection(connection_generation, &origin) =>
                            {
                                self.fail(message.to_string())
                            }
                            Err(_) => return,
                        }
                    } else {
                        let valid_route = if wanted_route.page == WorkspacePage::Dataset
                            && !wanted_route.dataset.as_ref().is_some_and(|name| {
                                self.catalog
                                    .with_untracked(|catalog| catalog.key_for_route(name).is_some())
                            }) {
                            WorkspaceRoute::default()
                        } else {
                            wanted_route
                        };
                        self.restore_workspace_route(valid_route);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub fn rescan_datasets(self, full: bool) {
        let origin = self.origin.get_untracked();
        let connection_generation = self.request_authority().connection_generation();
        let request_generation = self.begin_catalog_refresh_request();
        self.shell.status(if full {
            "Starting full catalog audit…"
        } else {
            "Starting incremental catalog scan…"
        });
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let rescan = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetsRescan,
            >(
                &origin,
                &empty,
                &newvolim_api_contracts::endpoints::CatalogRescanQuery { full },
            );
            let result = match rescan {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(mut scan) => {
                    while scan.running {
                        if !self.accepts_connection(connection_generation, &origin)
                            || !self.catalog_refresh_request_is_current(request_generation)
                        {
                            return;
                        }
                        self.shell.status(format!("Catalog: {}…", scan.phase));
                        gloo_timers::future::TimeoutFuture::new(250).await;
                        let status = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::DatasetsScanStatus,
                        >(&origin, &empty, &empty);
                        match match status {
                            Ok(target) => get_route(&target).await,
                            Err(error) => Err(error.into()),
                        } {
                            Ok(next)
                                if self.accepts_connection(connection_generation, &origin)
                                    && self
                                        .catalog_refresh_request_is_current(request_generation) =>
                            {
                                scan = next
                            }
                            Ok(_) | Err(_)
                                if !self.accepts_connection(connection_generation, &origin)
                                    || !self
                                        .catalog_refresh_request_is_current(request_generation) =>
                            {
                                return;
                            }
                            Ok(_) => return,
                            Err(message) => return self.fail(message.to_string()),
                        }
                    }
                    if let Some(message) = scan.error {
                        return self.fail(message.to_string());
                    }
                    let datasets = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::ListDatasets,
                    >(&origin, &empty, &empty);
                    match match datasets {
                        Ok(target) => get_route(&target).await,
                        Err(error) => Err(error.into()),
                    } {
                        Ok(list)
                            if self.accepts_connection(connection_generation, &origin)
                                && self.catalog_refresh_request_is_current(request_generation) =>
                        {
                            let count = list.entries.len();
                            self.apply_dataset_list(list);
                            self.shell.status(format!(
                                "Found {count} datasets in {:.2} s · {} metadata reused · {} read",
                                scan.elapsed_ms.unwrap_or(0) as f64 / 1000.0,
                                scan.metadata_reused,
                                scan.metadata_loaded,
                            ));
                        }
                        Ok(_) | Err(_)
                            if !self.accepts_connection(connection_generation, &origin)
                                || !self.catalog_refresh_request_is_current(request_generation) => {
                        }
                        Ok(_) => {}
                        Err(message) => self.fail(message.to_string()),
                    }
                }
                Err(message)
                    if self.accepts_connection(connection_generation, &origin)
                        && self.catalog_refresh_request_is_current(request_generation) =>
                {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub fn open(self, name: String) {
        let resolved = self.catalog.with_untracked(|catalog| {
            let key = catalog.key_for_route(&name)?;
            let record = catalog.record(&key)?.clone();
            let route_name = catalog.route_name(&key)?;
            Some((key, record, route_name))
        });
        let Some((dataset_key, record, route_name)) = resolved else {
            self.fail(format!(
                "Cannot open {name}: its canonical catalog identity is unavailable or ambiguous"
            ));
            return;
        };
        let route_token = dataset_key.route_token();
        if self.dataset_key.get_untracked().as_ref() == Some(&dataset_key) {
            let remount = self.route.page.get_untracked() != WorkspacePage::Dataset;
            self.route
                .apply(RouteCommand::PageOpened(WorkspacePage::Dataset));
            update_workspace_url(WorkspacePage::Dataset, Some(&route_token), None);
            if remount {
                // `<Show>` replaces the complete viewer subtree on workspace-page changes. Its
                // new canvas has no pixels even though semantic presentation state survived.
                self.resources
                    .render()
                    .apply(RenderCommand::PresentedKeyChanged(None));
                request_animation_frame(move || {
                    self.repaint_cached_volume_frame();
                    self.request_volume();
                });
            }
            return;
        }
        if !self.close_preserving_tab() {
            return;
        }
        self.open_datasets.update(|datasets| {
            if !datasets.contains(&dataset_key) {
                datasets.push(dataset_key.clone());
            }
        });
        save_open_datasets(&self.open_datasets.get_untracked());
        self.route
            .apply(RouteCommand::PageOpened(WorkspacePage::Dataset));
        let authority = crate::dataset_workspace::DatasetAuthority::from_record(
            self.origin.get_untracked(),
            &record,
        );
        if !self.activate_dataset_authority(authority) {
            return;
        }
        self.dataset.set(Some(route_name.clone()));
        self.dataset_key.set(Some(dataset_key));
        let had_cached = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some();
        update_workspace_url(WorkspacePage::Dataset, Some(&route_token), None);
        self.bootstrap_active_dataset(route_name, had_cached);
    }

    /// Install one catalogue authority after enforcing the dirty-owner and transport invariants.
    /// All open/refresh paths go through this method; the registry's lower-level primitives are
    /// private so a caller cannot leave a half-initialized owner behind.
    pub(in crate::app) fn activate_dataset_authority(
        self,
        authority: crate::dataset_workspace::DatasetAuthority,
    ) -> bool {
        let key = crate::catalog::CatalogDatasetKey {
            source_id: authority.source_id.clone(),
            dataset_id: authority.dataset_id.clone(),
        };
        let existing = self.resources.catalog_tab(&authority.origin, &key);
        if existing.as_ref().is_some_and(|owner| {
            owner.id.authority != authority && owner.dirty_annotations
        }) && !window()
            .confirm_with_message(
                "This dataset was republished. Discard its unsaved annotations and load the new publication?",
            )
            .unwrap_or(false)
        {
            if let Some(owner) = existing {
                self.resources
                    .block_catalog_for_publication_conflict(&authority.origin, &key);
                if let Some(socket) = owner.render.transport().socket() {
                    let _ = socket.borrow().ws.close();
                }
                owner.render.apply(RenderCommand::SocketDetached);
                owner.render.apply(RenderCommand::SocketSceneCleared);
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
            render.apply(RenderCommand::SocketDetached);
            render.apply(RenderCommand::SocketSceneCleared);
        }
        self.resources.activate_authority(authority);
        true
    }

    /// Complete bootstrap for a newly activated owner. Publication reconciliation and ordinary
    /// tab opening deliberately share this exact sequence.
    pub(in crate::app) fn bootstrap_active_dataset(self, route_name: String, had_cached: bool) {
        // The first orthogonal response decides whether this dataset has a volume. Starting from
        // Grid makes a later 3D dataset predictable without speculatively rendering one now.
        if !had_cached {
            self.resources
                .presentation()
                .apply(PresentationCommand::ViewSelected(ViewMode::Grid));
            self.resources
                .presentation()
                .apply(PresentationCommand::PaneLayoutSelected(
                    PanePreset::VolumeReview,
                ));
            self.resources
                .presentation()
                .apply(PresentationCommand::PreviousPaneRemembered(None));
        }
        self.shell.clear_error();
        self.resources
            .runtime()
            .apply(DatasetRuntimeCommand::VolumeAvailabilityChanged(None));
        self.shell.status(format!("Opening {route_name}…"));
        self.resources
            .presentation()
            .apply(PresentationCommand::DefaultViewPending(
                !had_cached
                    && self
                        .resources
                        .presentation()
                        .pending_shared_view()
                        .is_none(),
            ));
        self.refresh_layers();
        self.refresh_movies();
        self.refresh_bookmarks();
        self.refresh_sam_work_areas();
        self.refresh_features();
        self.refresh_annotations();
        if !had_cached {
            self.refresh_settings();
        }
        self.open_socket();
        if had_cached {
            self.shell.status(format!(
                "Restored cached view for {route_name}; refreshing metadata…"
            ));
        }
        // The panes mount on the next frame; ask for the first frames at their real sizes. The
        // first orthogonal reply brings the voxel shape and a centred crosshair.
        request_animation_frame(move || {
            if had_cached {
                self.repaint_cached_volume_frame();
                self.request_volume();
            }
        });
    }

    pub fn close(self) -> bool {
        self.close_inner(false)
    }

    pub fn close_tab(self, key: crate::catalog::CatalogDatasetKey) {
        let active = self.dataset_key.get_untracked().as_ref() == Some(&key);
        if active && !self.close() {
            return;
        }
        if !active {
            let origin = self.origin.get_untracked();
            let dirty = self
                .resources
                .catalog_tab(&origin, &key)
                .is_some_and(|owner| owner.dirty_annotations);
            if dirty
                && !window()
                    .confirm_with_message("Unsaved annotations will be lost. Close this dataset?")
                    .unwrap_or(false)
            {
                return;
            }
            self.resources.close_catalog(&origin, &key);
        }
        self.open_datasets
            .update(|datasets| datasets.retain(|dataset| dataset != &key));
        save_open_datasets(&self.open_datasets.get_untracked());
        if active {
            if let Some(next) = self.open_datasets.get_untracked().last().cloned() {
                let route = self
                    .catalog
                    .with_untracked(|catalog| catalog.record(&next).map(|_| next.route_token()));
                if let Some(route) = route {
                    self.open(route);
                }
            } else {
                self.route
                    .apply(RouteCommand::PageOpened(WorkspacePage::Datasets));
                update_workspace_url(WorkspacePage::Datasets, None, None);
            }
        }
    }

    /// Submit `dataset.build-pyramid` for `dataset` and follow it from the viewer.
    pub fn build_pyramid_job(self, dataset: String) {
        if !self.submit_typed_job::<BuildPyramidJob>(
            dataset.clone(),
            newvolim_protocol::BuildPyramidJobPayload::default(),
            JobOutputTarget::default(),
        ) {
            return;
        }
        self.job_store.presentation().track_pyramid(PyramidJobView {
            id: String::new(),
            dataset: dataset.clone(),
            state: JobLifecycleState::Accepted,
            percent: None,
            message: "Submitting…".into(),
        });
    }

    /// Reopen the current dataset from scratch: layers, pyramid shapes, tiles and both views.
    pub fn reload_dataset(self) {
        let Some(name) = self.dataset.get_untracked() else {
            return;
        };
        if self.close() {
            self.open(name);
        }
    }

    /// The see-through depth: shown at once, sent latest-only, then the volume follows.
    pub fn set_depth_scale(self, scale: f32) {
        self.resources
            .runtime()
            .apply(DatasetRuntimeCommand::DepthScaleChanged(scale));
        self.queue_settings();
    }

    pub fn set_timepoint(self, timepoint: u32) {
        let timepoint = timepoint.min(
            self.resources
                .workspace()
                .timepoint_count
                .get_untracked()
                .saturating_sub(1),
        );
        if timepoint == self.resources.workspace().timepoint.get_untracked() {
            return;
        }
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::TimepointSelected(timepoint));
        self.resources
            .runtime()
            .apply(DatasetRuntimeCommand::TilesInvalidated);
        // Decoded chunks are immutable and keyed by source revision + timepoint. Retaining them
        // is safe and makes returning to a timepoint or another tab immediate.
        self.close_line_profile();
        self.queue_settings();
        self.reload_timed_objects();
        self.on_tracking_timepoint();
    }

    pub fn set_time_selection_policy(self, policy: TimeSelectionPolicy) {
        if policy
            == self
                .resources
                .runtime()
                .time_selection_policy()
                .get_untracked()
        {
            return;
        }
        self.resources
            .runtime()
            .apply(DatasetRuntimeCommand::TimeSelectionPolicyChanged(policy));
        self.queue_settings();
    }

    /// Apply a feature presentation transition and execute its coalescible render effects in one
    /// place. UI controls must not reproduce this invalidation sequence themselves.
    pub(in crate::app) fn dispatch_feature(self, command: FeatureCommand) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let measurement = self.resources.measurements();
        let effects = self
            .resources
            .features()
            .dispatch(&command)
            .merge(measurement.dispatch(&command));
        if !measurement.enqueue_effects(effects) {
            return;
        }
        spawn_local(async move {
            // One browser turn coalesces pointer/slider bursts. Render and persistence paths are
            // themselves generation guarded, so only this latest joined state can be published.
            gloo_timers::future::TimeoutFuture::new(0).await;
            if self.workspace_requests.accepts_metadata(&identity) {
                self.execute_feature_effects(measurement.take_effects());
            } else {
                measurement.take_effects();
            }
        });
    }

    fn execute_feature_effects(self, effects: FeatureEffects) {
        if effects.label_presentation {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::LabelPresentationChanged);
        }
        if effects.object_presentation {
            self.resources
                .measurements()
                .apply(MeasurementCommand::ObjectPresentationChanged);
        }
        if effects.content_invalidation {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::LabelPixelsChanged);
        }
        if effects.plane_redraw {
            self.resources
                .measurements()
                .apply(MeasurementCommand::FeatureGenerationChanged);
        }
        if effects.marker_refresh {
            self.resources
                .measurements()
                .apply(MeasurementCommand::ObjectMarkerCacheUpdated(None));
        }
        if effects.tracking_objects_reveal {
            self.reveal_tracking_objects();
        }
        if effects.tracking_isolation_sync {
            self.sync_tracking_isolation();
        }
        if effects.tracking_highlight {
            self.highlight_track_label();
        }
        if effects.trail_reload {
            self.reload_trails();
        }
        if effects.series_reload {
            self.load_series();
        }
        if effects.lineage_series_reload
            && self.resources.features().series().get_untracked().mode == SeriesMode::Lineage
        {
            self.load_series();
        }
        if effects.volume_rebuild {
            self.request_volume();
        }
        if effects.persistence {
            // queue_settings is generation based: rapid slider input persists only the newest
            // joined presentation instead of spawning one write per DOM event.
            self.queue_settings();
        }
    }

    pub fn request_volume(self) {
        if !self
            .resources
            .active_tab()
            .is_some_and(|owner| owner.authority_current)
        {
            return;
        }
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        if !self
            .resources
            .presentation()
            .view_mode()
            .get_untracked()
            .shows_volume()
        {
            return;
        }
        // The server's storage assessment already says no route can draw this; trying the
        // browser, then each server route, only takes minutes to fail.
        let unrenderable = self
            .resources
            .presentation()
            .image_volume_visible()
            .get_untracked()
            .then(|| {
                self.resources
                    .workspace()
                    .layers
                    .get_untracked()
                    .iter()
                    .filter(|layer| layer.visible)
                    .find_map(|layer| layer.storage.as_ref()?.three_d_error.clone())
            })
            .flatten();
        if self
            .resources
            .runtime()
            .volume_unrenderable()
            .get_untracked()
            != unrenderable
        {
            self.resources
                .runtime()
                .apply(DatasetRuntimeCommand::VolumeAvailabilityChanged(
                    unrenderable.clone(),
                ));
        }
        if unrenderable.is_some() {
            return;
        }
        if self.resources.presentation().renderer().get_untracked() == Renderer::Browser {
            return self.render_in_browser(dataset);
        }
        let interactive = self.resources.render().presentation().preview();
        let in_flight_interactive = self
            .resources
            .render()
            .transport()
            .request_start()
            .filter(|request| self.active_volume_request_id() == Some(request.request_id))
            .is_some_and(|request| request.interactive);
        if self.active_volume_request_id().is_some()
            && !self.volume_lifecycle_refining()
            && !interactive
            && !in_flight_interactive
        {
            self.resources
                .render()
                .apply(RenderCommand::VolumeInvalidated);
            return;
        }
        let profile_key = self.volume_interaction_profile_key();
        let profile = self
            .resources
            .render()
            .interaction()
            .profiles()
            .get(&profile_key)
            .copied()
            .unwrap_or(VolumeInteractionProfile {
                scale: INTERACTION_SCALE_RANGE.0,
                telemetry: None,
                settled_ms: None,
            });
        let interactive_scale = if interactive {
            nearest_interaction_scale_bucket(profile.scale)
        } else {
            1.0
        };
        self.resources
            .render()
            .apply(RenderCommand::InteractionProfileSelected {
                scale: interactive_scale,
                telemetry: profile.telemetry,
            });
        let (width, height) = self
            .resources
            .render()
            .nodes()
            .volume_pane()
            .get_untracked()
            .map(|pane| {
                // A server image is displayed by CSS and gains no additional information from
                // device-pixel oversampling. On a 2× display the old policy rendered, encoded,
                // transferred and decoded four times as many pixels. Browser WebGPU still needs
                // the physical backing-store extent.
                let size = match self.resources.presentation().renderer().get_untracked() {
                    Renderer::Server => css_display_size(&pane),
                    Renderer::Browser => physical_size(&pane),
                };
                let size = self
                    .resources
                    .presentation()
                    .movie()
                    .get_untracked()
                    .map_or(size, |movie| {
                        fit_size_to_aspect(
                            size,
                            movie.default_render.width,
                            movie.default_render.height,
                        )
                    });
                if interactive {
                    scaled_preview_size(size, interactive_scale)
                } else {
                    size
                }
            })
            .unwrap_or((256, 256));
        let camera = self.resources.presentation().camera().get_untracked();
        let focus_xyz = self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .map(|shape| normalized_focus_xyz(self.render_lifecycle.effective_focus(), shape));
        let request_id = self.render_lifecycle.allocate_request_id();
        let presentation_key = self
            .render_lifecycle
            .presentation_key(self.current_scientific_scene());
        let preview_already_presented = self
            .resources
            .render()
            .presentation()
            .presented_key()
            .get_untracked()
            .as_ref()
            == Some(&presentation_key);
        let started_ms = js_sys::Date::now();
        let input_started_ms = self
            .resources
            .render()
            .interaction()
            .input_started_ms()
            .unwrap_or(started_ms);
        if !interactive {
            self.resources
                .render()
                .apply(RenderCommand::SettledInputStarted);
        }
        let lifecycle_token = self
            .resources
            .render()
            .transport()
            .request(presentation_key.clone(), "server");
        let owner_token = self
            .resources
            .active_tab()
            .map(|owner| owner.request_token)
            .expect("volume requests require an active dataset tab");
        self.resources
            .render()
            .apply(RenderCommand::RequestTrackingStarted(VolumeRequestStart {
                request_id,
                lifecycle_token,
                owner_token,
                presentation_key: presentation_key.clone(),
                input_started_ms,
                started_ms,
                interactive,
                scale: if interactive { interactive_scale } else { 1.0 },
                profile_key,
            }));
        self.resources
            .render()
            .apply(RenderCommand::VolumeSchedulingStarted);
        self.update_busy();
        let mut movie_scene = self.frame_volume_scene();
        // Camera is carried by the fixed render message. Keeping it out of scene identity is what
        // makes pointer motion a 88-byte binary request instead of a repeated scene document.
        if let Some(scene) = &mut movie_scene {
            scene.camera.orientation = [0.0, 0.0, 0.0, 1.0];
            scene.camera.focus_xyz = [0.0; 3];
            scene.camera.zoom = 1.0;
        }
        let sources = crate::transport::render::layer_source_authorities(
            &self.resources.workspace().layers.get_untracked(),
            self.resources.workspace().timepoint.get_untracked(),
        )
        .unwrap_or_default();
        let scene = VolumeScene {
            wire_version: newvolim_protocol::VOLUME_SCENE_VERSION,
            sources,
            object_overlays: self.object_overlay_requests(),
            selected_label_overlays: self.selected_label_overlay_requests(),
            instance_overlays: self.instance_overlay_requests(),
            movie_scene,
        };
        let installed_scene = self.resources.render().transport().wire_scene();
        let scene_revision = match installed_scene.clone() {
            Some((revision, installed)) if installed == scene => revision,
            _ => {
                let revision = self
                    .resources
                    .render()
                    .transport()
                    .allocate_scene_revision();
                let message = BinarySetVolumeScene {
                    scene_revision: revision,
                    scene: scene.clone(),
                };
                match self
                    .render_lifecycle
                    .send_binary(FrameSocketBinaryCommand::SetVolumeScene(message))
                {
                    Ok(()) => {}
                    Err(error) => {
                        self.resources
                            .render()
                            .apply(RenderCommand::LifecycleFailed(
                                lifecycle_token,
                                presentation_key.clone(),
                                error.clone(),
                            ));
                        self.resources
                            .render()
                            .apply(RenderCommand::RequestTrackingFinished);
                        self.update_busy();
                        return self.fail(error.to_string());
                    }
                }
                if let Some((previous, _)) = installed_scene {
                    let _ = self.render_lifecycle.send_binary(
                        FrameSocketBinaryCommand::RetireVolumeScene(BinaryRetireVolumeScene {
                            scene_revision: previous,
                        }),
                    );
                }
                self.resources
                    .render()
                    .apply(RenderCommand::SocketSceneInstalled(revision, scene));
                revision
            }
        };
        let render_intent = if interactive {
            newvolim_protocol::VolumeRenderIntent::Interactive
        } else if preview_already_presented {
            newvolim_protocol::VolumeRenderIntent::Final
        } else {
            newvolim_protocol::VolumeRenderIntent::Settled
        };
        let request = BinaryRenderVolume {
            request_id,
            view_generation: request_id,
            scene_revision,
            width,
            height,
            zoom: camera.zoom,
            focus_xyz,
            orientation: camera.orientation,
            render_intent,
            depth: false,
            lossy_interactive: interactive
                && self
                    .resources
                    .presentation()
                    .lossy_interactive_volume()
                    .get_untracked(),
        };
        match self
            .render_lifecycle
            .send_binary(FrameSocketBinaryCommand::RenderVolume(request))
        {
            Ok(()) => {}
            Err(error) => {
                self.resources
                    .render()
                    .apply(RenderCommand::LifecycleFailed(
                        lifecycle_token,
                        presentation_key.clone(),
                        error.clone(),
                    ));
                self.resources
                    .render()
                    .apply(RenderCommand::RequestTrackingFinished);
                self.update_busy();
                self.fail(error.to_string());
            }
        }
    }

    /// Move the crosshair to a voxel (from the sliders or the orientation box): the focus goes
    /// to that voxel's centre.
    pub fn move_crosshair(self, next: [u32; 3]) {
        let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() else {
            return;
        };
        let clamped = VoxelIndex::clamped(next, shape);
        let next_focus = clamped.center().into_array();
        let clamped = clamped.into_array();
        let moved = self.resources.workspace().focus.get_untracked() != next_focus;
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::FocusMoved(next_focus));
        if clamped != self.resources.workspace().crosshair.get_untracked() {
            self.resources
                .workspace()
                .commands()
                .dispatch(DatasetCommand::CrosshairMoved(clamped));
            self.show_cached_sam_propagation_slice(clamped[2]);
            if !self.uses_plane_tile_cache() {}
        }
        if moved
            && self
                .resources
                .presentation()
                .view_mode()
                .get_untracked()
                .shows_volume()
        {
            self.request_interactive_volume();
        }
    }

    /// Move the focus continuously (a pan): the crosshair follows as its floor, and the slices
    /// are re-cut only when that integer changes.
    pub fn set_focus(self, next: [f64; 3]) {
        let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() else {
            return;
        };
        let clamped = VoxelFocus::clamped(next, shape);
        let crosshair = clamped.containing_voxel(shape).into_array();
        let clamped = clamped.into_array();
        let moved = self.resources.workspace().focus.get_untracked() != clamped;
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::FocusMoved(clamped));
        if crosshair != self.resources.workspace().crosshair.get_untracked() {
            self.resources
                .workspace()
                .commands()
                .dispatch(DatasetCommand::CrosshairMoved(crosshair));
            self.show_cached_sam_propagation_slice(crosshair[2]);
            if !self.uses_plane_tile_cache() {}
        }
        if moved
            && self
                .resources
                .presentation()
                .view_mode()
                .get_untracked()
                .shows_volume()
        {
            self.request_interactive_volume();
        }
    }

    pub fn set_volume_center_locked(self, locked: bool) {
        if locked
            == self
                .resources
                .presentation()
                .volume_center_locked()
                .get_untracked()
        {
            return;
        }
        // Seed the independent target from the point that is currently on screen. Re-enabling
        // the lock deliberately snaps the volume back to the linked slice crosshair.
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeFocusChanged(
                self.render_lifecycle.effective_focus(),
            ));
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeCenterLockChanged(locked));
        self.request_interactive_volume();
    }

    /// Pan the volume target in the camera's screen plane. The target is stored in voxel XYZ,
    /// while the camera basis is physical XYZ, so anisotropic datasets are converted through
    /// their physical extents before the new target is clamped to the image.
    pub fn pan_volume_by(self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() else {
            return;
        };
        let (width, height) = self
            .resources
            .render()
            .nodes()
            .volume_pane()
            .get_untracked()
            .map(|pane| physical_size(&pane))
            .unwrap_or((256, 256));
        let short_side = width.min(height).max(1) as f64;
        let camera = self.resources.presentation().camera().get_untracked();
        let right = rotate_xyz(camera.orientation, [1.0, 0.0, 0.0]);
        let up = rotate_xyz(camera.orientation, [0.0, 1.0, 0.0]);
        let spacing = self.resources.workspace().voxel_spacing.get_untracked();
        let physical_extent: [f64; 3] =
            std::array::from_fn(|axis| f64::from(shape[axis].max(1)) * spacing[axis].max(1e-12));
        let longest_extent = physical_extent.iter().copied().fold(0.0_f64, f64::max);
        let world_per_pixel = f64::from(camera.zoom) * longest_extent / short_side;
        let current = self.render_lifecycle.effective_focus();
        let next = std::array::from_fn(|axis| {
            // Both components use grab-and-drag semantics: moving the pointer right/down moves
            // the rendered volume right/down. Browser Y grows downward, whereas the camera's
            // local up vector grows toward the top of the pane.
            let physical_delta = (-f64::from(dx) * f64::from(right[axis])
                - f64::from(dy) * f64::from(up[axis]))
                * world_per_pixel;
            (current[axis] + physical_delta / spacing[axis].max(1e-12))
                .clamp(0.0, f64::from(shape[axis].max(1)))
        });
        if next == current {
            return;
        }
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeFocusChanged(next));
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeCenterLockChanged(false));
        self.request_interactive_volume();
    }

    pub fn orbit_by(self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut camera = self.resources.presentation().camera().get_untracked();
        camera.orientation = drag_orientation(camera.orientation, dx, dy);
        self.resources
            .presentation()
            .apply(PresentationCommand::CameraChanged(camera));
        self.request_interactive_volume();
    }

    pub fn set_camera_roll(self, degrees: f32) {
        if !degrees.is_finite() {
            return;
        }
        let degrees = degrees.clamp(-180.0, 180.0);
        let mut camera = self.resources.presentation().camera().get_untracked();
        let delta = (degrees - camera.roll_degrees).to_radians();
        camera.orientation = roll_orientation(camera.orientation, delta);
        camera.roll_degrees = degrees;
        self.resources
            .presentation()
            .apply(PresentationCommand::CameraChanged(camera));
        self.request_interactive_volume();
    }

    pub fn zoom_by(self, factor: f32) {
        let mut camera = self.resources.presentation().camera().get_untracked();
        camera.zoom = (camera.zoom * factor).max(MIN_VOLUME_ZOOM);
        self.resources
            .presentation()
            .apply(PresentationCommand::CameraChanged(camera));
        self.request_interactive_volume();
    }

    pub fn set_renderer(self, renderer: Renderer) {
        self.shell.notice(None);
        if self.resources.presentation().renderer().get_untracked() != renderer {
            self.resources
                .presentation()
                .apply(PresentationCommand::RendererSelected(renderer));
            self.request_volume();
        }
    }

    pub fn set_view_mode(self, mode: ViewMode) {
        self.shell.notice(None);
        self.resources
            .presentation()
            .apply(PresentationCommand::ViewSelected(mode));
        if self
            .resources
            .measurements()
            .gate_editor()
            .get_untracked()
            .is_none()
            && self.resources.presentation().pane_preset().get_untracked()
                != PanePreset::TwoDProfile
        {
            if matches!(mode, ViewMode::Grid | ViewMode::Volume) {
                self.resources
                    .presentation()
                    .apply(PresentationCommand::PaneLayoutSelected(
                        PanePreset::VolumeReview,
                    ));
            } else if mode == ViewMode::Xy
                && self
                    .resources
                    .workspace()
                    .voxel_shape
                    .get_untracked()
                    .is_some_and(|shape| shape[2] == 1)
            {
                self.resources
                    .presentation()
                    .apply(PresentationCommand::PaneLayoutSelected(
                        PanePreset::TwoDReview,
                    ));
            }
        }
        // The mode's classes and hidden panes must reach browser layout before anything reads
        // clientWidth/clientHeight for the replacement geometry.
        request_animation_frame(move || {
            self.shell.layout_changed();
            self.request_volume();
        });
    }

    /// One channel edit: shown at once, sent latest-only, then both frames follow.
    pub fn set_channel(self, layer_id: u64, channel: usize, state: ChannelStateInput) {
        if self
            .resources
            .workspace()
            .channel_changed(layer_id, channel, state.clone())
        {
            self.resources
                .render()
                .apply(RenderCommand::ChannelTilesInvalidated);
        }
        let edit = ChannelEdit {
            layer_id,
            channel,
            state,
        };
        self.queue_scene_mutation(SceneMutation::Channel(edit));
    }

    /// Show or hide one image layer. With every image layer hidden, 3D shows the detection
    /// markers and annotations on an empty frame and 2D shows overlays on the background.
    pub fn set_layer_visible(self, layer_id: u64, visible: bool) {
        self.resources
            .workspace()
            .layer_visibility_changed(layer_id, visible);
        self.resources
            .render()
            .apply(RenderCommand::ChannelTilesInvalidated);
        self.queue_scene_mutation(SceneMutation::Visibility {
            layer: layer_id,
            visible,
        });
    }

    pub fn set_slice_window(self, layer_id: u64, channel: usize, window: [f64; 2]) {
        if !window.iter().all(|value| value.is_finite()) || window[0] >= window[1] {
            return;
        }
        self.resources
            .workspace()
            .slice_window_changed((layer_id, channel), window);
        self.resources
            .runtime()
            .apply(DatasetRuntimeCommand::TilesInvalidated);
        self.queue_sam_work_area_save();
        // The same transfer function drives slices and volumes. Persist it through the normal
        // channel edit path so the server renderer and browser scene planner see the same LUT.
        let state = self.resources.workspace().layers.with_untracked(|layers| {
            layers
                .iter()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter()
                        .find(|candidate| candidate.source_index == channel)
                })
                .map(|current| {
                    let mut state = current.to_input();
                    [state.window_start, state.window_end] = window;
                    state
                })
        });
        if let Some(state) = state {
            self.set_channel(layer_id, channel, state);
        }
    }

    pub(in crate::app) fn set_volume_channel_mode(
        self,
        layer_id: u64,
        channel: usize,
        mode: VolumeChannelMode,
        default_isovalue: f32,
    ) {
        self.resources.workspace().volume_channel_mode_changed(
            (layer_id, channel),
            mode,
            default_isovalue,
        );
        self.request_volume();
    }

    pub fn set_volume_channel_isovalue(self, layer_id: u64, channel: usize, value: f32) {
        if value.is_finite() {
            self.resources
                .workspace()
                .volume_isosurface_changed((layer_id, channel), value);
            self.request_volume();
        }
    }

    pub fn add_layer(self, layer_dataset: String) {
        let instance_id = format!(
            "image-{:.0}-{}",
            js_sys::Date::now(),
            self.resources.workspace().layers.get_untracked().len()
        );
        self.shell.status(format!("Adding layer {layer_dataset}…"));
        self.queue_scene_mutation(SceneMutation::Add(ImageInstanceAddRequest {
            dataset_id: layer_dataset,
            instance_id,
        }));
    }

    pub fn remove_image_layer(self, layer_id: u64) {
        self.queue_scene_mutation(SceneMutation::Remove { layer: layer_id });
    }

    pub fn move_image_layer(self, layer_id: u64, direction: i8) {
        self.queue_scene_mutation(SceneMutation::Order {
            layer: layer_id,
            edit: ImageInstanceOrderEdit { direction },
        });
    }
}
