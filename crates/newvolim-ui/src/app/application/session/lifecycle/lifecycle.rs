//! Dataset/session lifecycle service operations.
//! Part of the session lifecycle boundary.
use super::{Session, SessionIdentityCommand};
use crate::app::core::catalog_persistence::{
    save_catalog_expanded_paths, save_open_datasets, saved_open_datasets,
};
use crate::app::core::route_store::RouteStore;
use crate::app::services::analysis_store::AnalysisDomainStore;
use crate::app::services::catalog_view_store::{CatalogViewCommand, CatalogViewStore};
use crate::app::services::http_client::{delete_route, post_route};
use crate::app::services::image_view::PendingImageView;
use crate::app::services::job_store::JobStore;
use crate::app::services::plate_store::PlateDomainStore;
use crate::dataset_workspace::{CatalogAuthorityReconciliation, DatasetAuthority, DatasetCommand};
use crate::lifecycle::ResourcePhase;
use crate::navigation::VoxelFocus;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_presentation::{PaneId, ViewMode};
use crate::workspace_route::{update_workspace_url, WorkspacePage, WorkspaceRoute};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    DatasetImageDescriptor, DatasetList, LoginRequest, OrthogonalPlane as Plane,
    SegmentationPromptCapability,
};
use std::collections::HashSet;
use wasm_bindgen::prelude::*;

impl Session {
    pub(in crate::app) fn allocate_pane_id(self) -> PaneId {
        let id = self.next_pane_id.get_value();
        self.next_pane_id.set_value(id.wrapping_add(1));
        PaneId(id)
    }

    pub(in crate::app) fn cache_image_descriptor(self, descriptor: DatasetImageDescriptor) -> bool {
        let authority = self.resources.current_tab().id.authority;
        if !authority.matches_descriptor(&descriptor) {
            return false;
        }
        self.dataset_activation
            .bind_descriptor(authority, descriptor)
    }

    pub(in crate::app) fn open_from_image_view(self, view: PendingImageView) {
        let available = self.identity.catalog().with_untracked(|catalog| {
            catalog.record(&view.dataset).is_some_and(|record| {
                DatasetAuthority::from_record(view.authority.origin.clone(), record)
                    == view.authority
            })
        });
        if !available {
            self.pending_image_view.set_value(None);
            self.fail("The analysis image publication changed; select the object again");
            return;
        }
        let dataset = view.dataset.route_token();
        self.pending_image_view.set_value(Some(view.clone()));
        self.open(dataset);
        let activated = self
            .resources
            .active_tab()
            .is_some_and(|owner| owner.id.authority == view.authority);
        if !activated {
            self.pending_image_view.set_value(None);
            return;
        }
        if self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some()
        {
            self.apply_pending_image_view();
        }
    }

    pub(in crate::app) fn apply_pending_image_view(self) {
        let Some(view) = self.pending_image_view.get_value() else {
            return;
        };
        if self.identity.dataset_key().get_untracked().as_ref() != Some(&view.dataset) {
            return;
        }
        if !self
            .resources
            .active_tab()
            .is_some_and(|owner| owner.id.authority == view.authority)
        {
            self.pending_image_view.set_value(None);
            return;
        }
        let mut focus = view.focus;
        focus[2] = f64::from(view.cut) + 0.5;
        if let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() {
            let focus = VoxelFocus::clamped(focus, shape);
            self.resources
                .workspace()
                .commands()
                .dispatch(DatasetCommand::NavigationMoved {
                    focus: focus.into_array(),
                    crosshair: focus.containing_voxel(shape).into_array(),
                });
        }
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::PlaneZoomChanged {
                plane: Plane::Xy,
                zoom: view.zoom,
            });
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::TimepointSelected(view.timepoint));
        self.resources.workspace().image_layers_loaded(view.layers);
        self.resources
            .workspace()
            .slice_windows_restored(view.windows);
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::NavigationSeeded,
        );
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated,
        );
        self.pending_image_view.set_value(None);
        self.request_volume();
    }

    pub(in crate::app) fn sam_tool_supported(self, tool: AnnotationTool) -> bool {
        let required = match tool {
            AnnotationTool::SamPositive => SegmentationPromptCapability::PositivePoints,
            AnnotationTool::SamNegative => SegmentationPromptCapability::NegativePoints,
            AnnotationTool::SamBox => SegmentationPromptCapability::Boxes,
            AnnotationTool::SamPolygon
            | AnnotationTool::SamBrushAdd
            | AnnotationTool::SamBrushSubtract
            | AnnotationTool::SamBrushErase => SegmentationPromptCapability::DenseMask,
            _ => return true,
        };
        let selected = self.resources.segmentation().model_revision_id().get();
        self.resources
            .segmentation()
            .models()
            .get()
            .into_iter()
            .any(|model| {
                Some(&model.revision_id) == selected.as_ref() && model.prompts.contains(&required)
            })
    }

    pub(in crate::app) fn uses_plane_tile_cache(self) -> bool {
        self.resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some()
            && !self
                .resources
                .workspace()
                .pyramid_shapes_xyz
                .get_untracked()
                .is_empty()
    }

    /// Keep panes compatible with the dataset dimensionality regardless of whether state came
    /// from a fresh open, a cached tab, or a saved view. A one-slice image cannot satisfy
    /// XZ/YZ/volume panes, so a restored volume preset otherwise leaves permanent waiting panes.
    pub(in crate::app) fn constrain_layout_to_shape(self, shape: [u32; 3]) {
        if shape[2] != 1 {
            return;
        }
        // An unavailable persisted pane is an inspectable capability projection, not an
        // underlying layout to coerce. Replacing the current/default preset here would clear
        // that opaque envelope and silently turn a saved unavailable pane into XY.
        if self
            .resources
            .presentation()
            .unavailable_pane()
            .get_untracked()
            .is_some()
        {
            return;
        }
        let replacement = match self.resources.presentation().pane_preset().get_untracked() {
            PanePreset::VolumeReview => Some(PanePreset::TwoDReview),
            PanePreset::VolumeGate => Some(PanePreset::TwoDGate),
            PanePreset::VolumeMovie => Some(PanePreset::TwoDMovie),
            _ => None,
        };
        if let Some(preset) = replacement {
            self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::PaneLayoutSelected(
                    preset,
                ),
            );
        }
        if matches!(
            self.resources.presentation().view_mode().get_untracked(),
            ViewMode::Grid | ViewMode::Xz | ViewMode::Yz | ViewMode::Volume
        ) {
            self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::ViewSelected(
                    ViewMode::Xy,
                ),
            );
        }
    }

    pub(in crate::app) fn selected_sam_model_supports(self, plane: Plane) -> bool {
        let selected = self
            .resources
            .segmentation()
            .model_revision_id()
            .get_untracked();
        self.resources
            .segmentation()
            .models()
            .get_untracked()
            .into_iter()
            .find(|model| Some(model.revision_id.as_str()) == selected.as_deref())
            .is_none_or(|model| model.interactive_planes.contains(&plane))
    }

    pub(in crate::app) fn new() -> Self {
        let analysis = AnalysisDomainStore::new();
        let identity = super::identity_store::SessionIdentityStore::new(saved_open_datasets());
        let origin = identity.origin_signal();
        let dataset = identity.dataset_signal();
        let requests = super::requests::SessionRequestAuthority::new();
        let resources = super::resources::SessionResources::new();
        let workspace_requests = super::requests::WorkspaceRequestController::new(
            origin,
            dataset,
            requests,
            resources.workspace_contexts(),
        );
        let gates = super::gating::GateController::new(
            workspace_requests,
            resources.measurement_contexts(),
        );
        let render_lifecycle = super::render_lifecycle::RenderLifecycleController::new(
            dataset,
            resources.render_contexts(),
        );
        let annotations = super::annotation_controller::AnnotationController::new(
            resources.annotation_contexts(),
        );
        let shell = super::shell_controller::SessionShellController::new();
        let instance_overlay_render =
            super::instance_overlays::InstanceOverlayRenderController::new(
                resources.render_contexts(),
                workspace_requests,
                shell,
            );
        let proofread = super::proofread_controller::ProofreadController::new(
            resources.label_contexts(),
            resources.annotation_contexts(),
            workspace_requests,
            shell,
        );
        let movie_playback = super::movie_playback_controller::MoviePlaybackController::new(
            resources.render_contexts(),
            workspace_requests,
        );
        let movie_requests = super::movie_request_controller::MovieRequestController::new(
            resources.render_contexts(),
            workspace_requests,
            shell,
        );
        let measurement_requests =
            super::measurement_request_controller::MeasurementRequestController::new(
                resources.measurement_contexts(),
                workspace_requests,
            );
        #[cfg(feature = "ui-ribbon-vessel")]
        let vessel_tracing = super::vessel_tracing_controller::VesselTracingController::new(
            workspace_requests,
            resources.features(),
            shell,
        );
        #[cfg(any(
            feature = "ui-ribbon-tracking",
            feature = "ui-pane-gating",
            feature = "ui-pane-tracking",
            feature = "ui-overlay-tracking"
        ))]
        let tracking_requests = super::tracking_request_controller::TrackingRequestController::new(
            resources.tracking_contexts(),
            workspace_requests,
            shell,
        );
        let plate = PlateDomainStore::new();
        let feature_manifest = super::feature_manifest_controller::FeatureManifestController::new(
            resources.label_contexts(),
            workspace_requests,
            shell,
        );
        let reviews = super::review_controller::ReviewController::new(
            resources.label_contexts(),
            workspace_requests,
            gates,
            shell,
        );
        let object_interactions =
            super::object_interaction_controller::ObjectInteractionController::new(
                resources.measurement_contexts(),
                workspace_requests,
                shell,
            );
        let object_queries = super::object_query_controller::ObjectQueryController::new(
            resources.measurement_contexts(),
            workspace_requests,
            shell,
        );
        let label_inspection = super::label_inspection_controller::LabelInspectionController::new(
            resources.label_contexts(),
            workspace_requests,
            shell,
        );
        let segmentation_trash =
            super::segmentation_trash_controller::SegmentationTrashController::new(
                resources.label_contexts(),
                workspace_requests,
                shell,
            );
        let annotation_mutations =
            super::annotation_mutation_controller::AnnotationMutationController::new(
                resources.annotation_contexts(),
                workspace_requests,
                annotations,
                shell,
            );
        let segment_maps = super::segment_map_controller::SegmentMapController::new(
            resources.label_contexts(),
            workspace_requests,
            shell,
        );
        let route = RouteStore::new(WorkspaceRoute::parse(
            &window().location().search().unwrap_or_default(),
        ));
        let job_store = JobStore::new();
        let connection =
            super::lifecycle_coordinators::ConnectionCoordinator::new(identity, requests);
        let dataset_activation = super::lifecycle_coordinators::DatasetActivationCoordinator::new(
            resources.dataset_activation(),
            shell,
        );
        let navigation =
            super::lifecycle_coordinators::WorkspaceNavigationCoordinator::new(route, job_store);
        let feature_effects = super::lifecycle_coordinators::FeatureEffectCoordinator::new(
            workspace_requests,
            resources.workspace_contexts(),
        );
        let session = Self {
            analysis_actions: super::capabilities::AnalysisActions::new(
                route, analysis, origin, requests, shell,
            ),
            plate_actions: super::capabilities::PlateActions::new(
                route,
                plate,
                origin,
                requests,
                Callback::new(move |plates| {
                    identity.dispatch(super::identity_store::SessionIdentityCommand::PlatesLoaded(
                        plates,
                    ));
                }),
            ),
            analysis,
            identity,
            catalog_view: CatalogViewStore::new(),
            resources,
            route,
            connection,
            dataset_activation,
            navigation,
            feature_effects,
            workspace_requests,
            gates,
            feature_manifest,
            reviews,
            object_interactions,
            object_queries,
            label_inspection,
            segmentation_trash,
            render_lifecycle,
            annotations,
            annotation_mutations,
            segment_maps,
            instance_overlay_render,
            proofread,
            movie_playback,
            movie_requests,
            measurement_requests,
            #[cfg(any(
                feature = "ui-ribbon-tracking",
                feature = "ui-pane-gating",
                feature = "ui-pane-tracking",
                feature = "ui-overlay-tracking"
            ))]
            tracking_requests,
            #[cfg(feature = "ui-ribbon-vessel")]
            vessel_tracing,
            shell,
            job_store,
            surface_display: StoredValue::new(None),
            scene_context: StoredValue::new(None),
            next_pane_id: StoredValue::new(128),
            pending_image_view: StoredValue::new(None),
            plate,
        };
        // Allocate shared display controllers under the session root owner, before any
        // dataset pane mounts. Their signals must survive tab/component replacement.
        let _ = session.surface_controller();
        let _ = session.scene_context();
        let refresh_revision = resources.render().invalidation().volume_refresh_revision();
        let observed_revision = StoredValue::new(refresh_revision.get_untracked());
        Effect::new(move || {
            let revision = refresh_revision.get();
            if observed_revision.get_value() != revision {
                observed_revision.set_value(revision);
                session.request_volume();
            }
        });
        session
    }

    pub(in crate::app) fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&JsValue::from_str(&message));
        self.shell.error(Some(message.to_string()));
    }

    pub(in crate::app) fn volume_lifecycle_pending(self) -> bool {
        matches!(
            self.resources.render().transport().lifecycle().phase(),
            ResourcePhase::Requested { .. } | ResourcePhase::Refining { .. }
        )
    }

    pub(in crate::app) fn volume_lifecycle_refining(self) -> bool {
        matches!(
            self.resources.render().transport().lifecycle().phase(),
            ResourcePhase::Refining { .. }
        )
    }

    pub(in crate::app) fn active_volume_request_id(self) -> Option<u64> {
        let start = self.resources.render().transport().request_start()?;
        (!start.owner_token.cancelled()
            && self
                .resources
                .render()
                .transport()
                .lifecycle()
                .accepts(start.lifecycle_token, &start.presentation_key))
        .then_some(start.request_id)
    }

    pub(in crate::app) fn update_busy(self) {
        let busy = self.volume_lifecycle_pending()
            || self.resources.render().invalidation().scene_mutation_busy()
            || self.resources.render().invalidation().settings_inflight()
            || self.resources.annotations().loading.get_untracked()
            || self
                .resources
                .measurements()
                .feature_loading()
                .get_untracked();
        self.shell.busy(busy);
    }

    pub(in crate::app) fn login(self, username: String, password: String) {
        let (origin, connection, request_generation) = self.connection.begin_auth();
        self.shell.clear_error();
        self.shell.status("Signing in…");
        spawn_local(async move {
            let request = LoginRequest { username, password };
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AuthLogin,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(auth)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.identity
                        .dispatch(SessionIdentityCommand::AuthenticationResolved(auth));
                    self.connect();
                }
                Err(message)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.fail(message.to_string());
                }
                _ => {}
            }
        });
    }

    /// Sign in as the server's passwordless guest.
    pub(in crate::app) fn login_guest(self) {
        let (origin, connection, request_generation) = self.connection.begin_auth();
        self.shell.clear_error();
        self.shell.status("Signing in as guest…");
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AuthGuest,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(auth)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.identity
                        .dispatch(SessionIdentityCommand::AuthenticationResolved(auth));
                    self.connect();
                }
                Err(message)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.fail(message.to_string())
                }
                _ => {}
            }
        });
    }

    /// The signed-in account may view but not change data or run jobs; the server refuses
    /// those operations anyway, this only disables their controls.
    pub(crate) fn readonly(self) -> bool {
        self.identity
            .auth_session()
            .get()
            .is_some_and(|auth| auth.readonly)
    }

    pub(in crate::app) fn logout(self) {
        if !self.confirm_discard_all_dirty(
            "Unsaved annotations exist in one or more dataset tabs. Sign out and discard them?",
        ) {
            return;
        }
        let (origin, connection, request_generation) = self.connection.begin_auth();
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AuthLogout,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(auth)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.close_inner(true);
                    self.resources.clear_tabs();
                    save_open_datasets(&[]);
                    self.identity
                        .dispatch(SessionIdentityCommand::WorkspaceCleared);
                    self.identity
                        .dispatch(SessionIdentityCommand::AuthenticationResolved(auth));
                    self.analysis.apply(
                        crate::app::services::analysis_store::AnalysisCommand::CollectionsLoaded(
                            Vec::new(),
                        ),
                    );
                    self.analysis.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayCollection(
                            None,
                        ),
                    );
                    self.analysis.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayEmbedding(
                            None,
                        ),
                    );
                    self.analysis.apply(
                        crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(
                            None,
                        ),
                    );
                    self.route
                        .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                            WorkspacePage::Datasets,
                        ));
                }
                Err(message)
                    if self
                        .connection
                        .accepts_auth(&origin, connection, request_generation) =>
                {
                    self.fail(message.to_string())
                }
                _ => {}
            }
        });
    }

    pub(in crate::app) fn apply_dataset_list(self, list: DatasetList) {
        let dataset_names = list
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>();
        self.identity
            .dispatch(SessionIdentityCommand::CatalogLoaded(list));
        let available = self
            .identity
            .catalog()
            .get_untracked()
            .entries
            .iter()
            .map(crate::catalog::CatalogDatasetKey::from_entry)
            .collect::<HashSet<_>>();
        let origin = self.identity.origin().get_untracked();
        let active_catalog_key = self.identity.dataset_key().get_untracked();
        let owners = self.resources.catalog_tabs(&origin);
        let mut retain_unavailable = HashSet::new();
        let mut active_recovered = false;
        for owner in owners {
            let key = owner.key.clone();
            let replacement = self.identity.catalog().with_untracked(|catalog| {
                catalog
                    .record(&key)
                    .map(|record| DatasetAuthority::from_record(origin.clone(), record))
            });
            if let Some(candidate) = replacement.as_ref() {
                if owner.id.authority.reconcile_catalog_candidate(candidate)
                    == CatalogAuthorityReconciliation::RetainCurrent
                {
                    // Recover the authority owned by the tab, not the possibly provisional
                    // catalogue candidate. Exact descriptor proof is monotonic within one
                    // immutable publication.
                    let recovered = self.resources.recover_exact_authority(&owner.id.authority);
                    active_recovered |= recovered && active_catalog_key.as_ref() == Some(&key);
                    continue;
                }
            }
            if active_catalog_key.as_ref() == Some(&key) && replacement.is_some() {
                // The active transition below tears down transport and performs a complete
                // bootstrap. Never partially replace it in this owner reconciliation loop.
                continue;
            }
            if owner.dirty_annotations
                && !window()
                    .confirm_with_message(
                        if replacement.is_some() {
                            "This dataset was republished. Discard its unsaved annotations and replace the cached tab?"
                        } else {
                            "This dataset disappeared from the catalogue. Discard its unsaved annotations and close the tab?"
                        },
                    )
                    .unwrap_or(false)
            {
                retain_unavailable.insert(key);
            } else {
                self.resources.close_catalog(&origin, &key);
            }
        }
        let mut open_datasets = self.identity.open_datasets().get_untracked();
        open_datasets.retain(|key| available.contains(key) || retain_unavailable.contains(key));
        self.identity
            .dispatch(SessionIdentityCommand::OpenDatasetsChanged(open_datasets));
        self.identity
            .dispatch(SessionIdentityCommand::DatasetLocatorsChanged(
                dataset_names,
            ));
        self.catalog_view
            .apply(CatalogViewCommand::ExpandedPathsReconciled(
                self.identity
                    .catalog()
                    .get_untracked()
                    .available_folder_paths(),
            ));
        let mut active_removed = false;
        let mut active_replaced = false;
        if let Some(active_key) = self.identity.dataset_key().get_untracked() {
            let replacement = self
                .identity
                .catalog()
                .with_untracked(|catalog| catalog.record(&active_key).cloned());
            let route_name = self
                .identity
                .catalog()
                .with_untracked(|catalog| catalog.route_name(&active_key));
            if let Some(route_name) = route_name {
                self.identity
                    .dispatch(SessionIdentityCommand::ActiveRouteChanged(route_name));
            }
            let current_owner = self.resources.catalog_tab(&origin, &active_key);
            if let Some(authority) = replacement.as_ref().and_then(|record| {
                let authority = DatasetAuthority::from_record(origin.clone(), record);
                let retain_current = current_owner.as_ref().is_some_and(|owner| {
                    owner.id.authority.reconcile_catalog_candidate(&authority)
                        == CatalogAuthorityReconciliation::RetainCurrent
                });
                (!retain_current).then_some(authority)
            }) {
                if self.activate_dataset_authority(authority) {
                    active_replaced = true;
                }
            } else if replacement.is_none() && !retain_unavailable.contains(&active_key) {
                active_removed = true;
                self.identity
                    .dispatch(SessionIdentityCommand::ActiveDatasetCleared);
            }
        }
        save_open_datasets(&self.identity.open_datasets().get_untracked());
        if active_replaced {
            let route_name = self.identity.dataset().get_untracked().unwrap_or_default();
            self.bootstrap_active_dataset(route_name, false);
        } else if active_recovered {
            let route_name = self.identity.dataset().get_untracked().unwrap_or_default();
            self.bootstrap_active_dataset(route_name, true);
        } else if active_removed {
            if let Some(next) = self
                .identity
                .open_datasets()
                .get_untracked()
                .iter()
                .rev()
                .find(|key| available.contains(*key))
                .cloned()
            {
                self.open(next.route_token());
            } else {
                self.route
                    .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                        WorkspacePage::Datasets,
                    ));
                update_workspace_url(WorkspacePage::Datasets, None, None);
            }
        }
        save_catalog_expanded_paths(&self.catalog_view.expanded_paths.get_untracked());
    }

    pub(in crate::app) fn refresh_catalog_metadata(self) {
        let origin = self.identity.origin().get_untracked();
        let connection = self.request_authority().connection_generation();
        let request_generation = self.begin_catalog_refresh_request();
        self.shell.status("Refreshing image metadata…");
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DatasetsMetadataRefresh,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(list)
                    if self.accepts_connection(connection, &origin)
                        && self.catalog_refresh_request_is_current(request_generation) =>
                {
                    self.apply_dataset_list(list);
                    self.shell.status("Image metadata refreshed");
                }
                Err(message)
                    if self.accepts_connection(connection, &origin)
                        && self.catalog_refresh_request_is_current(request_generation) =>
                {
                    self.fail(message.to_string())
                }
                _ => {}
            }
        });
    }

    pub(in crate::app) fn close_preserving_tab(self) -> bool {
        self.close_inner(true)
    }

    pub(in crate::app) fn close_inner(self, preserve_tab: bool) -> bool {
        let closing_tab = self
            .resources
            .workspace()
            .identity
            .get_untracked()
            .map(|identity| identity.tab_key());
        if !preserve_tab
            && self
                .resources
                .annotations()
                .layers
                .get_untracked()
                .iter()
                .any(|layer| layer.dirty)
            && !window()
                .confirm_with_message("Unsaved annotations will be lost. Close this dataset?")
                .unwrap_or(false)
        {
            return false;
        }
        // Stop the active owner's transport before switching the registry to the staging owner.
        // Its decoded caches and presentation signals remain owned by the inactive tab.
        let closing_render = self.resources.render();
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::DefaultViewPending(
                false,
            ),
        );
        let mask_session = self.resources.segmentation().mask_session().get_untracked();
        let mask_dataset = self.identity.dataset().get_untracked();
        let mask_origin = self.identity.origin().get_untracked();
        let delete_mask_session = self
            .resources
            .segmentation()
            .work_area()
            .get_untracked()
            .is_none();
        closing_render.cancel_async_presentations();
        if let Some(socket) = closing_render.transport().socket() {
            let _ = socket.borrow().ws.close();
        }
        closing_render.apply(crate::app::services::render_store::RenderCommand::SocketDetached);
        closing_render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
        if preserve_tab {
            self.resources.deactivate_tab();
        } else if let Some(key) = closing_tab.as_ref() {
            self.resources.close_tab(key);
        }
        if delete_mask_session {
            if let (Some(session), Some(dataset)) = (mask_session, mask_dataset) {
                spawn_local(async move {
                    let empty = newvolim_protocol::NoParameters {};
                    if let Ok(target) = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::SamMaskSessionDelete,
                    >(
                        &mask_origin,
                        &newvolim_api_contracts::endpoints::DatasetItemPath {
                            dataset,
                            id: session.id,
                        },
                        &empty,
                    ) {
                        let _ = delete_route(&target).await;
                    }
                });
            }
        }
        self.identity
            .dispatch(SessionIdentityCommand::ActiveDatasetCleared);
        self.job_store.presentation().clear_label_preview();
        self.resources
            .runtime()
            .apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::LayoutReadinessChanged(
                false,
            ));
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::NavigationSeedCleared,
        );
        self.update_busy();
        true
    }

    pub(in crate::app) fn show_jobs(self) {
        let selected = self.navigation.show_jobs();
        self.hydrate_full_catalog();
        self.refresh_jobs();
        if let Some(id) = selected {
            self.select_job(id);
        }
    }

    /// Apply a URL selected by browser history. Navigation methods may call the URL writer, but
    /// it detects that this route is already current and therefore cannot create a history loop.
    pub(in crate::app) fn restore_workspace_route(self, route: WorkspaceRoute) {
        self.navigation.restore(route.clone());
        match route.page {
            WorkspacePage::Datasets => {
                self.route
                    .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                        WorkspacePage::Datasets,
                    ))
            }
            WorkspacePage::Dataset => {
                if let Some(dataset) = route.dataset {
                    self.open(dataset);
                } else {
                    self.route
                        .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                            WorkspacePage::Datasets,
                        ));
                }
            }
            WorkspacePage::Search => {
                self.route
                    .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                        WorkspacePage::Search,
                    ));
            }
            WorkspacePage::Jobs => {
                self.job_store.clear_selection();
                self.show_jobs();
                if let Some(job) = route.job {
                    self.select_job(job);
                }
            }
            WorkspacePage::Plates => {
                self.plate_actions.show_plates();
                if let Some(plate) = route.plate {
                    self.plate_actions.open_plate(plate);
                } else {
                    self.plate
                        .apply(crate::app::services::plate_store::PlateCommand::Closed);
                }
            }
            WorkspacePage::Analysis => {
                self.analysis_actions.show_analysis();
                if let Some(collection) = route.collection {
                    self.analysis_actions.open_collection(collection);
                } else {
                    self.analysis.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayCollection(
                            None,
                        ),
                    );
                }
            }
        }
    }

    pub(in crate::app) fn show_upload(self) {
        self.navigation.show_upload();
        self.refresh_jobs();
    }
}
