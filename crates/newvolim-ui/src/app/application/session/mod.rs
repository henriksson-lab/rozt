//! Composition owner for one browser user session.

#[cfg(feature = "ui-page-analysis")]
#[path = "analysis/analysis_inspector_controller.rs"]
pub(in crate::app) mod analysis_inspector_controller;
#[path = "annotation/annotation_controller.rs"]
mod annotation_controller;
#[path = "annotation/box_annotations.rs"]
mod box_annotations;
#[path = "annotation/annotation_editors.rs"]
mod annotation_editors;
#[path = "annotation/annotation_mutation_controller.rs"]
mod annotation_mutation_controller;
#[path = "annotation/annotation_placement.rs"]
mod annotation_placement;
#[path = "annotation/annotations.rs"]
mod annotations;
mod capabilities;
#[path = "catalog/catalog_controller.rs"]
pub(in crate::app) mod catalog_controller;
mod feature_manifest_controller;
#[path = "analysis/gating.rs"]
mod gating;
#[path = "lifecycle/identity_store.rs"]
mod identity_store;
#[path = "annotation/instance_annotations.rs"]
mod instance_annotations;
#[path = "annotation/instance_overlays.rs"]
pub(in crate::app) mod instance_overlays;
#[path = "jobs/job_controller.rs"]
mod job_controller;
#[path = "jobs/jobs.rs"]
mod jobs;
#[path = "segmentation/label_inspection_controller.rs"]
mod label_inspection_controller;
#[path = "segmentation/labels.rs"]
mod labels;
#[path = "annotation/layer_loader.rs"]
mod layer_loader;
#[path = "lifecycle/lifecycle.rs"]
mod lifecycle;
#[path = "lifecycle/lifecycle_coordinators.rs"]
mod lifecycle_coordinators;
#[path = "analysis/measurement_request_controller.rs"]
mod measurement_request_controller;
#[path = "analysis/measurements.rs"]
mod measurements;
#[path = "catalog/metadata_controller.rs"]
pub(in crate::app) mod metadata_controller;
#[path = "movie/movie_playback_controller.rs"]
mod movie_playback_controller;
#[path = "movie/movie_request_controller.rs"]
mod movie_request_controller;
#[path = "movie/movies.rs"]
mod movies;
#[path = "analysis/object_interaction_controller.rs"]
mod object_interaction_controller;
#[path = "analysis/object_query_controller.rs"]
mod object_query_controller;
#[cfg(feature = "ui-page-plates")]
#[path = "analysis/plate_statistics_controller.rs"]
pub(in crate::app) mod plate_statistics_controller;
#[path = "segmentation/proofread.rs"]
mod proofread;
#[path = "segmentation/proofread_controller.rs"]
mod proofread_controller;
#[path = "rendering/raw_plane_controller.rs"]
pub(in crate::app) mod raw_plane_controller;
mod render;
#[path = "rendering/render_lifecycle.rs"]
mod render_lifecycle;
#[path = "lifecycle/requests.rs"]
mod requests;
#[path = "lifecycle/resources.rs"]
mod resources;
#[path = "annotation/review_controller.rs"]
mod review_controller;
#[cfg(any(feature = "ui-ribbon-sam", feature = "ui-overlay-sam"))]
mod sam;
#[path = "rendering/scene.rs"]
mod scene;
#[path = "rendering/scene_context_controller.rs"]
pub(in crate::app) mod scene_context_controller;
#[path = "segmentation/segment_map_controller.rs"]
mod segment_map_controller;
#[path = "segmentation/segmentation_trash_controller.rs"]
mod segmentation_trash_controller;
#[path = "lifecycle/shell_controller.rs"]
mod shell_controller;
#[path = "rendering/surface_controller.rs"]
pub(in crate::app) mod surface_controller;
#[path = "segmentation/surface_paint.rs"]
pub(in crate::app) mod surface_paint;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
#[path = "tracking/tracking.rs"]
mod tracking;
#[cfg(feature = "ui-pane-tracking")]
#[path = "tracking/tracking_panel_controller.rs"]
pub(in crate::app) mod tracking_panel_controller;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
#[path = "tracking/tracking_request_controller.rs"]
mod tracking_request_controller;
#[cfg(feature = "ui-ribbon-vessel")]
#[path = "vessel/vessel_tracing.rs"]
mod vessel_tracing;
#[cfg(feature = "ui-ribbon-vessel")]
#[path = "vessel/vessel_tracing_controller.rs"]
mod vessel_tracing_controller;

use crate::app::core::camera::rotate_xyz;
use crate::app::core::catalog_persistence::save_open_datasets;
use crate::app::core::render_policy::{
    fit_size_to_aspect, nearest_interaction_scale_bucket, scaled_preview_size,
    INTERACTION_SCALE_RANGE, MIN_VOLUME_ZOOM,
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
    feature_store::{
        FeatureCommand, FeatureDomainStore, FeatureEffects, LabelCommand,
        MeasurementPresentationCommand, ObjectCommand, ProofreadCommand, TrackingCommand,
        VesselCommand,
    },
    job_store::PyramidJobView,
    measurement_store::{MeasurementCommand, MeasurementDomainStore},
    placement_store::PlacementDomainStore,
    plate_store::PlateDomainStore,
    presentation_store::{PresentationCommand, PresentationDomainStore},
    render_store::{RenderCommand, RenderStore, VolumeInteractionProfile, VolumeRequestStart},
    segmentation_store::{SegmentationCommand, SegmentationDomainStore},
};
use crate::dataset_workspace::DatasetCommand;
use crate::navigation::{VoxelFocus, VoxelIndex};
use crate::plane_mapping::{
    drag_orientation, normalized_focus_xyz, roll_orientation, vertical_orbit_drag,
};
use crate::scene_requests::SceneMutation;
use crate::session_shell::SessionShellCommand;
use crate::tracking_state::SeriesMode;
use crate::transport::render::api_origin;
use crate::ui_capabilities::PaneCapability as PanePreset;
use crate::workspace_presentation::{Renderer, ViewMode};
use crate::workspace_route::{update_workspace_url, WorkspacePage, WorkspaceRoute};
use capabilities::{AnalysisActions, PlateActions};
use identity_store::{SessionIdentityCommand, SessionIdentityStore};
use leptos::prelude::*;
use leptos::task::spawn_local;
use lifecycle_coordinators::{
    ConnectionCoordinator, DatasetActivationCoordinator, FeatureEffectCoordinator,
    WorkspaceNavigationCoordinator,
};
use newvolim_protocol::{
    BinaryRenderVolume, BinaryRetireVolumeScene, BinarySetVolumeScene, BuildPyramidJob,
    ChannelEdit, ChannelStateInput, FrameSocketBinaryCommand, ImageInstanceAddRequest,
    ImageInstanceOrderEdit, JobLifecycleState, JobOutputTarget, TimeSelectionPolicy, VolumeScene,
};
use requests::{SessionRequestAuthority, WorkspaceRequestController};
use resources::SessionResources;

/// Everything the page knows, as signals; `Copy` so every component and closure can hold it.
#[derive(Clone, Copy)]
pub(in crate::app) struct Session {
    surface_display: StoredValue<Option<surface_controller::SurfaceController>>,
    scene_context: StoredValue<Option<scene_context_controller::SceneContextController>>,
    /// Feature workflows with their own request authority are addressed explicitly rather than
    /// reached through a Session `Deref` compatibility projection.
    pub(in crate::app) analysis_actions: AnalysisActions,
    pub(in crate::app) plate_actions: PlateActions,
    /// Active-tab scientific state is owned by domain stores. Components address these owners
    /// directly; the composition root does not mirror their projections as compatibility fields.
    pub(in crate::app) analysis: AnalysisDomainStore,
    /// Connection, catalogue, authentication, and active-dataset identity have one transition
    /// owner. Presentation receives only read projections through this handle.
    pub(in crate::app) identity: SessionIdentityStore,
    /// Catalog-page state survives route changes and consumes the same authoritative catalog.
    pub(in crate::app) catalog_view: CatalogViewStore,
    /// Live per-tab owners. The legacy snapshot store remains only while domain call sites are
    /// migrated; new request scopes are always attached to these owners.
    pub(in crate::app) resources: SessionResources,
    pub(in crate::app) route: RouteStore,
    connection: ConnectionCoordinator,
    dataset_activation: DatasetActivationCoordinator,
    navigation: WorkspaceNavigationCoordinator,
    feature_effects: FeatureEffectCoordinator,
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
    movie_requests: movie_request_controller::MovieRequestController,
    measurement_requests: measurement_request_controller::MeasurementRequestController,
    #[cfg(any(
        feature = "ui-ribbon-tracking",
        feature = "ui-pane-gating",
        feature = "ui-pane-tracking",
        feature = "ui-overlay-tracking"
    ))]
    tracking_requests: tracking_request_controller::TrackingRequestController,
    #[cfg(feature = "ui-ribbon-vessel")]
    vessel_tracing: vessel_tracing_controller::VesselTracingController,
    pub(in crate::app) shell: shell_controller::SessionShellController,
    pub(in crate::app) job_store: JobStore,
    /// A dataset may publish a bookmark named `Default view` as its canonical multi-image
    /// presentation. Apply it only on a genuinely fresh open; cached tabs and explicit shared
    /// links always take precedence.
    pub(in crate::app) next_pane_id: StoredValue<u8>,
    pub(in crate::app) pending_image_view: StoredValue<Option<PendingImageView>>,

    /// Plate workspace state and request identity share one lifecycle owner.
    pub(in crate::app) plate: PlateDomainStore,
}

impl Session {
    pub(in crate::app) fn begin_catalog_refresh_request(self) -> u64 {
        self.connection.begin_catalog()
    }

    pub(in crate::app) fn catalog_refresh_request_is_current(self, generation: u64) -> bool {
        self.connection.accepts_catalog(generation)
    }

    pub(in crate::app) fn request_authority(self) -> SessionRequestAuthority {
        self.connection.request_authority()
    }

    pub(in crate::app) fn dispatch_ui(self, command: SessionShellCommand) {
        self.shell.dispatch(command);
    }

    pub(in crate::app) fn set_ui_status(self, status: impl Into<String>) {
        self.dispatch_ui(SessionShellCommand::StatusChanged(status.into()));
    }

    pub(in crate::app) fn clear_ui_error(self) {
        self.dispatch_ui(SessionShellCommand::ErrorChanged(None));
    }

    pub(in crate::app) fn mark_layout_changed(self) {
        self.dispatch_ui(SessionShellCommand::LayoutChanged);
    }
    pub(in crate::app) fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.connection.accepts_connection(generation, origin)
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
        let origin = match api_origin(
            &protocol,
            &page_origin,
            &self.shell.origin_entry_projection().get_untracked(),
        ) {
            Ok(origin) => origin,
            Err(message) => return self.fail(message.to_string()),
        };
        let previous_origin = self.identity.origin().get_untracked();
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
            self.resources.render().reset_authority();
            self.identity
                .dispatch(SessionIdentityCommand::AuthorityCleared);
            self.resources
                .segmentation()
                .apply(SegmentationCommand::ModelsLoaded(Vec::new()));
            self.resources
                .segmentation()
                .apply(SegmentationCommand::ModelSelected(None));
        }
        self.job_store.reset_authority(authority_changed);
        let connection_generation = self.connection.begin_connection(origin.clone());
        // A reconnect is a new authority epoch even when its URL is unchanged.  Retire the old
        // render client and revoke every dataset request before installing credentials for the
        // replacement connection.
        self.resources.rotate_connection_epoch();
        self.analysis.retire_requests();
        self.identity
            .dispatch(SessionIdentityCommand::ConnectionChanged(origin.clone()));
        self.shell.clear_error();
        self.identity
            .dispatch(SessionIdentityCommand::AuthenticationStarted);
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
                    self.identity
                        .dispatch(SessionIdentityCommand::AuthenticationChecked);
                    return self.fail(message.to_string());
                }
                Err(_) => return,
            };
            crate::transport::render::install_view_scope(&auth.view_session);
            crate::transport::render::install_render_client(auth.render_client);
            self.resources.install_render_client(auth.render_client);
            self.identity
                .dispatch(SessionIdentityCommand::AuthenticationResolved(auth.clone()));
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
                        // cost. In particular, Base+ sorts before Small and Tiny. Pick the default
                        // deliberately instead of making catalog ordering a policy: micro-SAM's
                        // light-microscopy ViT-B gives the cleanest single-click lumen masks on
                        // light-sheet data (refinement clicks reuse its embedding), then the
                        // responsive SAM2.1 Tiny.
                        let default = ["microsam-vit-b-lm", "sam2.1-hiera-tiny"]
                            .iter()
                            .find_map(|id| models.iter().find(|model| model.model_id == *id))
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
            let wanted_route =
                WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
            self.shell.status(format!("Listing datasets at {origin}…"));
            let datasets = if wanted_route.page == WorkspacePage::Dataset {
                if let Some(dataset) = wanted_route.dataset.clone() {
                    match crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::ResolveDatasetCatalog,
                    >(
                        &origin,
                        &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                        &empty,
                    ) {
                        Ok(target) => get_route(&target).await,
                        Err(error) => Err(error.into()),
                    }
                } else {
                    Err("dataset route has no dataset identity".to_owned().into())
                }
            } else {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::ListDatasets,
                >(&origin, &empty, &empty)
                {
                    Ok(target) => get_route(&target).await,
                    Err(error) => Err(error.into()),
                }
            };
            match datasets {
                Ok(list) if self.accepts_connection(connection_generation, &origin) => {
                    self.shell
                        .status(format!("{} datasets at {origin}", list.entries.len()));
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
                                let dataset_key =
                                    self.identity.catalog().with_untracked(|catalog| {
                                        catalog.key_for_route(&shared.dataset_id)
                                    });
                                if let Some(dataset_key) = dataset_key {
                                    self.open_with_shared_view(
                                        dataset_key.route_token(),
                                        Some(shared),
                                    );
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
                                self.identity
                                    .catalog()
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

    /// Open the browser catalog and hydrate its full tree on demand. Direct dataset URLs start
    /// from a one-record catalog, so they do not pay the complete catalog transfer unless the user
    /// actually visits this page.
    pub(in crate::app) fn show_datasets(self) {
        self.route
            .apply(RouteCommand::PageOpened(WorkspacePage::Datasets));
        update_workspace_url(WorkspacePage::Datasets, None, None);
        self.hydrate_full_catalog();
    }

    pub(in crate::app) fn hydrate_full_catalog(self) {
        let needs_hydration = self
            .identity
            .catalog()
            .with_untracked(|catalog| catalog.partial && !catalog.hydration_in_flight);
        if !needs_hydration {
            return;
        }
        self.identity
            .dispatch(SessionIdentityCommand::CatalogHydrationStarted);
        let origin = self.identity.origin().get_untracked();
        let connection_generation = self.request_authority().connection_generation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let result = match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::ListDatasets,
            >(&origin, &empty, &empty)
            {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(list) if self.accepts_connection(connection_generation, &origin) => {
                    self.apply_dataset_list(list)
                }
                Ok(_) => {}
                Err(error) if self.accepts_connection(connection_generation, &origin) => {
                    self.identity
                        .dispatch(SessionIdentityCommand::CatalogHydrationFailed);
                    self.fail(error.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub fn rescan_datasets(self, full: bool) {
        let origin = self.identity.origin().get_untracked();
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
        self.open_with_shared_view(name, None);
    }

    /// A saved view belongs to its destination tab, not whichever tab happened to be active
    /// while its network response arrived. Stage it inside the owner activation transaction.
    fn open_with_shared_view(
        self,
        name: String,
        shared_view: Option<newvolim_protocol::SharedView>,
    ) {
        let resolved = self.identity.catalog().with_untracked(|catalog| {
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
        if self.identity.dataset_key().get_untracked().as_ref() == Some(&dataset_key) {
            let remount = self.route.page.get_untracked() != WorkspacePage::Dataset;
            self.route
                .apply(RouteCommand::PageOpened(WorkspacePage::Dataset));
            update_workspace_url(WorkspacePage::Dataset, Some(&route_token), None);
            if let Some(shared) = shared_view {
                self.resources
                    .presentation()
                    .apply(PresentationCommand::SharedViewStaged(Some(shared)));
                self.try_apply_pending_shared_view();
            }
            if remount {
                // `<Show>` replaces the complete viewer subtree on workspace-page changes. Its
                // new canvas has no pixels even though semantic presentation state survived.
                // Retire request/decode ownership from the detached target while keeping the
                // cached frame; otherwise an orphaned refinement can block both replay and a
                // replacement request indefinitely.
                self.resources
                    .render()
                    .apply(RenderCommand::PresentationTargetRemounted);
                request_animation_frame(move || {
                    self.repaint_cached_volume_frame();
                    self.request_volume();
                });
            }
            return;
        }
        let mut open_datasets = self.identity.open_datasets().get_untracked();
        if !open_datasets.contains(&dataset_key) {
            open_datasets.push(dataset_key.clone());
        }
        let authority = crate::dataset_workspace::DatasetAuthority::from_record(
            self.identity.origin().get_untracked(),
            &record,
        );
        // A dataset switch is one observable transition. Previously the active identity was
        // cleared, the tab list changed, the dataset page mounted, and only then the new identity
        // appeared. Effects reacted to those intermediate states and started/cancelled unrelated
        // work, while the clicked tab appeared late. Batch the owner switch and publish the tab,
        // route and active identity together after the new authority is installed.
        let activated = batch({
            let route_name = route_name.clone();
            let dataset_key = dataset_key.clone();
            move || {
                if !self.close_preserving_tab() || !self.activate_dataset_authority(authority) {
                    return false;
                }
                self.identity
                    .dispatch(SessionIdentityCommand::DatasetActivated {
                        route_name,
                        key: dataset_key,
                        open_datasets,
                    });
                if let Some(shared) = shared_view {
                    self.resources
                        .presentation()
                        .apply(PresentationCommand::SharedViewStaged(Some(shared)));
                }
                self.route
                    .apply(RouteCommand::PageOpened(WorkspacePage::Dataset));
                true
            }
        });
        if !activated {
            return;
        }
        save_open_datasets(&self.identity.open_datasets().get_untracked());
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
        let activated = self.dataset_activation.activate(authority);
        if activated {
            self.identity
                .dispatch(SessionIdentityCommand::ActiveOwnerReplaced);
        }
        activated
    }

    /// Complete bootstrap for a newly activated owner. Publication reconciliation and ordinary
    /// tab opening deliberately share this exact sequence.
    pub(in crate::app) fn bootstrap_active_dataset(self, route_name: String, had_cached: bool) {
        self.prepare_active_dataset(route_name.clone(), had_cached);
        self.refresh_layers();
        // A direct dataset URL starts with the catalog's deliberately weak authority while the
        // background scan is still hashing metadata. Only the image descriptor may run under
        // that authority: it is the proof which upgrades the tab to an exact immutable revision.
        // Starting feature, annotation, settings and socket work here creates a thundering herd
        // against the same cold network dataset, only to cancel every response when the exact
        // authority replaces this owner. The descriptor completion continues bootstrap directly
        // under the exact owner without fetching the same descriptor twice.
        if self
            .workspace_requests
            .identity()
            .is_some_and(|identity| identity.tab_id.authority.is_provisional())
        {
            return;
        }
        self.bootstrap_exact_dataset_services(route_name, had_cached);
    }

    pub(in crate::app) fn prepare_active_dataset(self, route_name: String, had_cached: bool) {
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
    }

    pub(in crate::app) fn bootstrap_exact_dataset_services(
        self,
        route_name: String,
        had_cached: bool,
    ) {
        self.refresh_movies();
        self.refresh_bookmarks();
        self.sam_actions().refresh_sam_work_areas();
        self.refresh_features();
        self.refresh_annotations();
        if !had_cached
            && self
                .resources
                .presentation()
                .pending_shared_view()
                .is_none()
        {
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
        let active = self.identity.dataset_key().get_untracked().as_ref() == Some(&key);
        if active && !self.close() {
            return;
        }
        if !active {
            let origin = self.identity.origin().get_untracked();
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
        let mut open_datasets = self.identity.open_datasets().get_untracked();
        open_datasets.retain(|dataset| dataset != &key);
        self.identity
            .dispatch(SessionIdentityCommand::OpenDatasetsChanged(open_datasets));
        save_open_datasets(&self.identity.open_datasets().get_untracked());
        if active {
            if let Some(next) = self
                .identity
                .open_datasets()
                .get_untracked()
                .last()
                .cloned()
            {
                let route = self
                    .identity
                    .catalog()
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
        let Some(name) = self.identity.dataset().get_untracked() else {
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
        self.tracking_actions().on_tracking_timepoint();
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
        self.feature_effects.dispatch(
            command,
            move |effects| self.execute_feature_effects(effects),
        );
    }

    pub(in crate::app) fn dispatch_label(self, command: LabelCommand) {
        self.dispatch_feature(FeatureCommand::Label(command));
    }

    pub(in crate::app) fn dispatch_proofread(self, command: ProofreadCommand) {
        self.dispatch_feature(FeatureCommand::Proofread(command));
    }

    pub(in crate::app) fn dispatch_object(self, command: ObjectCommand) {
        let reload = match &command {
            ObjectCommand::SetMarkerFilter { layer, .. }
            | ObjectCommand::SetGeneGroupVisible { layer, .. }
            | ObjectCommand::ShowAllGeneGroups { layer } => Some(layer.as_str().to_owned()),
            _ => None,
        };
        self.dispatch_feature(FeatureCommand::Object(command));
        if let Some(name) = reload {
            self.refresh_object_layer_planes(name);
        }
    }

    pub(in crate::app) fn dispatch_measurement(self, command: MeasurementPresentationCommand) {
        self.dispatch_feature(FeatureCommand::Measurement(command));
    }

    pub(in crate::app) fn dispatch_tracking(self, command: TrackingCommand) {
        self.dispatch_feature(FeatureCommand::Tracking(command));
    }

    pub(in crate::app) fn dispatch_vessel(self, command: VesselCommand) {
        self.dispatch_feature(FeatureCommand::Vessel(command));
    }

    fn execute_feature_effects(self, effects: FeatureEffects) {
        if effects.label.presentation {
            self.resources
                .features()
                .dispatch_label(&LabelCommand::PresentationRevisionChanged);
        }
        if effects.object.presentation {
            self.resources
                .measurements()
                .apply(MeasurementCommand::ObjectPresentationChanged);
        }
        if effects.label.content {
            self.resources
                .features()
                .dispatch_label(&LabelCommand::PixelsChanged);
        }
        if effects.render.plane {
            self.resources
                .measurements()
                .apply(MeasurementCommand::FeatureGenerationChanged);
        }
        if effects.render.markers {
            self.resources
                .measurements()
                .apply(MeasurementCommand::ObjectMarkerCacheUpdated(None));
        }
        if effects.tracking.objects_reveal {
            self.tracking_actions().reveal_tracking_objects();
        }
        if effects.tracking.isolation_sync {
            self.tracking_actions().sync_tracking_isolation();
        }
        if effects.tracking.highlight {
            self.tracking_actions().highlight_track_label();
        }
        if effects.tracking.trails {
            self.tracking_actions().reload_trails();
        }
        if effects.tracking.series {
            self.tracking_actions().load_series();
        }
        if effects.tracking.lineage_series
            && self.resources.features().series().get_untracked().mode == SeriesMode::Lineage
        {
            self.tracking_actions().load_series();
        }
        if effects.render.volume {
            self.request_volume();
        }
        if effects.persistence {
            // queue_settings is generation based: rapid slider input persists only the newest
            // joined presentation instead of spawning one write per DOM event.
            self.queue_settings();
        }
    }

    pub fn request_volume(self) {
        // Snapshot authority spans metadata staging, asynchronous peer restoration,
        // and final layout commit. Never schedule the provisional default volume.
        if !crate::restore_readiness::volume_restore_ready(
            self.resources
                .presentation()
                .pending_shared_view()
                .is_some(),
            self.pending_image_view.get_value().is_some_and(|view| {
                self.resources
                    .active_tab()
                    .is_some_and(|owner| owner.id.authority == view.authority)
            }),
            self.movie_requests.comparison_pending(),
        ) {
            return;
        }
        if !self
            .resources
            .active_tab()
            .is_some_and(|owner| owner.authority_current)
        {
            return;
        }
        let Some(dataset) = self.identity.dataset().get_untracked() else {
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
        // Do not enter a render lifecycle until source authority is installed. A scene with
        // zero sources is rejected by the server and cannot yield the frame which retires it.
        // Borrow, do not clone: layers carry their whole displacement fields.
        let timepoint = self.resources.workspace().timepoint.get_untracked();
        let sources = match self.resources.workspace().layers.with_untracked(|layers| {
            crate::transport::render::layer_source_authorities(layers, timepoint)
        }) {
            Ok(sources) if !sources.is_empty() => sources,
            Ok(_) => return,
            Err(message) => return self.fail(message),
        };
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
        // A detached/hidden pane has no render target. Do not turn transient zero layout
        // into a completed 1x1 camera image; the pane mount/layout effect retries dirty work.
        if self
            .resources
            .render()
            .nodes()
            .volume_pane()
            .get_untracked()
            .is_none_or(|pane| {
                !pane.is_connected() || pane.client_width() <= 1 || pane.client_height() <= 1
            })
        {
            self.resources
                .render()
                .apply(RenderCommand::VolumeInvalidated);
            return;
        }
        if self.resources.presentation().renderer().get_untracked() == Renderer::Browser {
            return self.render_in_browser(dataset);
        }
        let interactive = self.resources.render().presentation().preview();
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
                lossy_quality: None,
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
        // Coalesce identical demand while the final image is rendering or decoding. A layout
        // notification is not a new invalidation; differing source/camera/extent still queues work.
        if !interactive
            && self
                .resources
                .render()
                .transport()
                .request_start()
                .is_some_and(|start| {
                    !start.interactive
                        && self.active_volume_request_id() == Some(start.request_id)
                        && !start.owner_token.cancelled()
                        && start.presentation_key.matches_target(
                            &presentation_key,
                            start.output_size,
                            [width, height],
                        )
                })
        {
            self.resources
                .render()
                .apply(RenderCommand::VolumeDemandSatisfied);
            return;
        }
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
        let cached = self.resources.render().presentation().cached_frame();
        if !interactive
            && cached.as_ref().is_some_and(|frame| {
                frame.presentation_key.reusable_final_for(
                    &presentation_key,
                    [frame.width, frame.height],
                    [width, height],
                    frame.progress,
                    frame.codec,
                )
            })
        {
            self.resources
                .render()
                .apply(RenderCommand::VolumeDemandSatisfied);
            self.resources
                .render()
                .apply(RenderCommand::SettledInputStarted);
            return;
        }
        // A useful image of this immutable scene is already visible while the camera settles.
        // Refine to final without reading back/encoding/transferring a discarded high-res preview.
        let interaction_preview_available = self
            .resources
            .render()
            .interaction()
            .input_started_ms()
            .is_some();
        let preview_already_presented = self
            .resources
            .render()
            .presentation()
            .presented_key()
            .get_untracked()
            .as_ref()
            .is_some_and(|shown| {
                shown == &presentation_key
                    || (interaction_preview_available && shown.same_scene(&presentation_key))
            });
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
                output_size: [width, height],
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
        let scene = VolumeScene {
            wire_version: newvolim_protocol::VOLUME_SCENE_VERSION,
            sources,
            object_overlays: self.object_overlay_requests(),
            selected_label_overlays: self.selected_label_overlay_requests(),
            instance_overlays: self.instance_overlay_requests(),
            movie_scene,
            top_overlay_revision: crate::app::features::fitting::FittingState::get()
                .map_or(0, |fitting| fitting.top_overlay_revision().get_untracked()),
        };
        let installed_scene = self.resources.render().transport().wire_scene();
        let scene_revision = match installed_scene.clone() {
            Some((revision, _))
                if self
                    .resources
                    .render()
                    .transport()
                    .wire_scene_matches(&scene, presentation_key.scene.refresh_revision) =>
            {
                revision
            }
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
                    .get_untracked()
                && profile.lossy_quality.is_some(),
            interactive_quality: if interactive {
                profile.lossy_quality.unwrap_or(0)
            } else {
                0
            },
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
        let crosshair_moved = self.resources.workspace().crosshair.get_untracked() != clamped;
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::NavigationMoved {
                focus: next_focus,
                crosshair: clamped,
            });
        if crosshair_moved {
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
            && self
                .resources
                .presentation()
                .volume_center_locked()
                .get_untracked()
        {
            self.request_focus_following_volume();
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
        let crosshair_moved = self.resources.workspace().crosshair.get_untracked() != crosshair;
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::NavigationMoved {
                focus: clamped,
                crosshair,
            });
        if crosshair_moved {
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
            && self
                .resources
                .presentation()
                .volume_center_locked()
                .get_untracked()
        {
            self.request_focus_following_volume();
        }
    }

    /// A linked 3D view follows the 2D crosshair, but a 2D drag moves the focus on every pointer
    /// event and each 3D request rebuilds the whole scene request (per instance). Follow at most
    /// every `FOLLOW_MS`, with a trailing request so the 3D view always ends on the last focus.
    fn request_focus_following_volume(self) {
        const FOLLOW_MS: f64 = 120.0;
        thread_local! {
            static LAST_MS: std::cell::Cell<f64> = const { std::cell::Cell::new(f64::NEG_INFINITY) };
            static TRAILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let now = js_sys::Date::now();
        let since = now - LAST_MS.with(std::cell::Cell::get);
        if since >= FOLLOW_MS {
            LAST_MS.with(|last| last.set(now));
            self.request_interactive_volume();
            return;
        }
        if TRAILING.with(|pending| pending.replace(true)) {
            return;
        }
        let wait = (FOLLOW_MS - since).ceil().max(1.0) as u32;
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(wait).await;
            TRAILING.with(|pending| pending.set(false));
            LAST_MS.with(|last| last.set(js_sys::Date::now()));
            self.request_interactive_volume();
        });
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
        let previous_focus = self.render_lifecycle.effective_focus();
        // Seed the independent target from the point that is currently on screen. Re-enabling
        // the lock deliberately snaps the volume back to the linked slice crosshair.
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeFocusChanged(previous_focus));
        self.resources
            .presentation()
            .apply(PresentationCommand::VolumeCenterLockChanged(locked));
        // Unlocking preserves the visible camera. Re-render only if relinking
        // actually moves its target to a different slice focus.
        if self.render_lifecycle.effective_focus() != previous_focus {
            self.request_interactive_volume();
        }
    }

    /// Pan the volume target in the camera's screen plane. The target is stored in voxel XYZ,
    /// while the camera basis is physical XYZ, so anisotropic datasets are converted through
    /// their physical extents. The target is not clamped to the reference image: placed layers
    /// beside it must be reachable (bounded only by `MAX_NORMALIZED_FOCUS` extents).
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
            let limit = crate::plane_mapping::MAX_NORMALIZED_FOCUS * f64::from(shape[axis].max(1));
            (current[axis] + physical_delta / spacing[axis].max(1e-12)).clamp(-limit, limit)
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
        // Direct-manipulation is the default: dragging the visible face down pulls it down. The
        // optional inversion restores camera-orbit semantics for users accustomed to that model.
        let vertical = vertical_orbit_drag(
            dy,
            self.resources
                .presentation()
                .vertical_orbit_inverted()
                .get_untracked(),
        );
        camera.orientation = drag_orientation(camera.orientation, dx, vertical);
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
    pub fn set_channel(self, layer_id: u64, channel: u32, state: ChannelStateInput) {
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

    pub fn set_slice_window(self, layer_id: u64, channel: u32, window: [f64; 2]) {
        if !window.iter().all(|value| value.is_finite()) || window[0] >= window[1] {
            return;
        }
        self.resources
            .workspace()
            .slice_window_changed((layer_id, channel), window);
        self.sam_actions().queue_sam_work_area_save();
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
        channel: u32,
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

    pub fn set_volume_channel_isovalue(self, layer_id: u64, channel: u32, value: f32) {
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
