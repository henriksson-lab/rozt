// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn allocate_pane_id(self) -> PaneId {
        let id = self.next_pane_id.get_value();
        self.next_pane_id.set_value(id.wrapping_add(1));
        PaneId(id)
    }

    pub(super) fn cached_image_descriptor(self, dataset: &str) -> Option<DatasetImageDescriptor> {
        self.image_resources
            .try_update_value(|pool| pool.descriptor(dataset))
            .flatten()
    }

    pub(super) fn cache_image_descriptor(
        self,
        descriptor: DatasetImageDescriptor,
    ) -> DatasetResourceKey {
        self.image_resources
            .try_update_value(|pool| pool.bind(descriptor))
            .expect("image resource pool is live")
    }

    pub(super) fn open_from_image_view(self, view: PendingImageView) {
        let dataset = view.dataset.clone();
        self.pending_image_view.set_value(Some(view));
        self.open(dataset);
    }

    pub(super) fn apply_pending_image_view(self, dataset: &str) {
        let Some(view) = self.pending_image_view.get_value() else {
            return;
        };
        if view.dataset != dataset {
            return;
        }
        self.pending_image_view.set_value(None);
        let mut focus = view.focus;
        focus[2] = f64::from(view.cut) + 0.5;
        if let Some(shape) = self.workspace.voxel_shape.get_untracked() {
            let focus = VoxelFocus::clamped(focus, shape);
            self.workspace.focus.set(focus.into_array());
            self.workspace
                .crosshair
                .set(focus.containing_voxel(shape).into_array());
        }
        self.workspace
            .zoom_2d
            .update(|zooms| *zooms.get_mut(Plane::Xy) = view.zoom);
        self.workspace.timepoint.set(view.timepoint);
        self.workspace.layers.set(view.layers);
        self.workspace.slice_windows.set(view.windows);
        self.navigation_seeded.set_value(true);
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
    }

    pub(super) fn sam_tool_supported(self, tool: AnnotationTool) -> bool {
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
        let selected = self.segmentation.model_revision_id.get();
        self.segmentation.models.get().into_iter().any(|model| {
            Some(&model.revision_id) == selected.as_ref() && model.prompts.contains(&required)
        })
    }

    pub(super) fn uses_plane_tile_cache(self) -> bool {
        self.workspace.voxel_shape.get_untracked().is_some()
            && !self.workspace.pyramid_shapes_xyz.get_untracked().is_empty()
    }

    /// Keep panes compatible with the dataset dimensionality regardless of whether state came
    /// from a fresh open, a cached tab, or a saved view. A one-slice image cannot satisfy
    /// XZ/YZ/volume panes, so a restored volume preset otherwise leaves permanent waiting panes.
    pub(super) fn constrain_layout_to_shape(self, shape: [u32; 3]) {
        if shape[2] != 1 {
            return;
        }
        let replacement = match self.pane_preset.get_untracked() {
            PanePreset::VolumeReview => Some(PanePreset::TwoDReview),
            PanePreset::VolumeGate => Some(PanePreset::TwoDGate),
            PanePreset::VolumeMovie => Some(PanePreset::TwoDMovie),
            _ => None,
        };
        if let Some(preset) = replacement {
            self.pane_preset.set(preset);
        }
        if matches!(
            self.view_mode.get_untracked(),
            ViewMode::Grid | ViewMode::Xz | ViewMode::Yz | ViewMode::Volume
        ) {
            self.view_mode.set(ViewMode::Xy);
        }
    }

    pub(super) fn selected_sam_model_supports(self, plane: Plane) -> bool {
        let selected = self.segmentation.model_revision_id.get_untracked();
        self.segmentation
            .models
            .get_untracked()
            .into_iter()
            .find(|model| Some(model.revision_id.as_str()) == selected.as_deref())
            .is_none_or(|model| model.interactive_planes.contains(&plane))
    }

    pub(super) fn new() -> Self {
        let workspace = DatasetWorkspace::new();
        let annotations = AnnotationDomainStore::new();
        let render = RenderStore::new();
        let analysis = AnalysisDomainStore::new();
        let segmentation = SegmentationDomainStore::new();
        let measurements = MeasurementDomainStore::new();
        let features = FeatureDomainStore::new();
        let placement = PlacementDomainStore::new();
        let presentation = PresentationDomainStore::new();
        Self {
            workspace,
            annotations,
            render,
            analysis,
            segmentation,
            measurements,
            features,
            placement,
            presentation,
            origin: RwSignal::new(String::new()),
            origin_entry: RwSignal::new(String::new()),
            datasets: RwSignal::new(Vec::new()),
            catalog: RwSignal::new(CatalogStore::with_expanded_paths(
                saved_catalog_expanded_paths(),
            )),
            catalog_view: CatalogViewStore::new(),
            dataset: RwSignal::new(None),
            open_datasets: RwSignal::new(saved_open_datasets()),
            tab_workspaces: StoredValue::new(TabWorkspaceStore::default()),
            route: RouteStore::new(WorkspaceRoute::parse(
                &window().location().search().unwrap_or_default(),
            )),
            auth_session: RwSignal::new(None),
            auth_checked: RwSignal::new(false),
            connection_generation: StoredValue::new(0),
            job_store: JobStore::new(),
            image_resources: StoredValue::new(DatasetResourcePool::default()),
            next_pane_id: StoredValue::new(128),
            pending_image_view: StoredValue::new(None),
            plate: PlateDomainStore::new(),
            tile_generation: RwSignal::new(js_sys::Date::now() as u64),
            dataset_layout_ready: RwSignal::new(false),
            navigation_seeded: StoredValue::new(false),
            layout_tick: RwSignal::new(0),
            camera: RwSignal::new(Camera::default()),
            view_mode: RwSignal::new(ViewMode::Grid),
            pane_preset: RwSignal::new(PanePreset::VolumeReview),
            previous_preset: StoredValue::new(None),
            analysis_split_ratio: RwSignal::new(saved_analysis_split_ratio()),
            grid_split_ratio: RwSignal::new(saved_grid_split_ratio()),
            centered_2d_zoom: RwSignal::new(true),
            volume_focus: RwSignal::new([0.0; 3]),
            volume_center_locked: RwSignal::new(true),
            image_volume_visible: RwSignal::new(true),
            lossy_interactive_volume: RwSignal::new(false),
            renderer: RwSignal::new(Renderer::Server),
            status: RwSignal::new("Not connected".into()),
            error: RwSignal::new(None),
            notice: RwSignal::new(None),
            volume_unrenderable: RwSignal::new(None),
            panel_open: RwSignal::new(true),
            busy: RwSignal::new(false),
            depth_scale: RwSignal::new(1.0),
            time_selection_policy: RwSignal::new(TimeSelectionPolicy::Nearest),
        }
    }

    pub(super) fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&JsValue::from_str(&message));
        self.error.set(Some(message));
    }

    pub(super) fn volume_lifecycle_pending(self) -> bool {
        self.render
            .volume_lifecycle
            .try_get_value()
            .is_some_and(|lifecycle| {
                matches!(
                    lifecycle.phase(),
                    ResourcePhase::Requested { .. } | ResourcePhase::Refining { .. }
                )
            })
    }

    pub(super) fn volume_lifecycle_refining(self) -> bool {
        self.render
            .volume_lifecycle
            .try_get_value()
            .is_some_and(|lifecycle| matches!(lifecycle.phase(), ResourcePhase::Refining { .. }))
    }

    pub(super) fn active_volume_request_id(self) -> Option<u64> {
        let start = self.render.volume_request_start.get_value()?;
        self.render
            .volume_lifecycle
            .try_get_value()
            .is_some_and(|lifecycle| {
                lifecycle.accepts(start.lifecycle_token, &start.presentation_key)
            })
            .then_some(start.request_id)
    }

    pub(super) fn update_busy(self) {
        let busy = self.volume_lifecycle_pending()
            || self.render.channel_inflight.get_value()
            || self.render.settings_inflight.get_value()
            || self.annotations.loading.get_untracked()
            || self.measurements.feature_loading.get_untracked();
        self.busy.set(busy);
    }

    pub(super) fn login(self, username: String, password: String) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        self.status.set("Signing in…".into());
        spawn_local(async move {
            let request = LoginRequest { username, password };
            match post_json::<AuthSession, _>(&auth_login_url(&origin), &request).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.connect();
                }
                Err(message) => {
                    self.fail(message);
                }
            }
        });
    }

    /// Sign in as the server's passwordless guest.
    pub(super) fn login_guest(self) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        self.status.set("Signing in as guest…".into());
        spawn_local(async move {
            match post_json::<AuthSession, _>(&auth_guest_url(&origin), &()).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.connect();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    /// The signed-in account may view but not change data or run jobs; the server refuses
    /// those operations anyway, this only disables their controls.
    pub(crate) fn readonly(self) -> bool {
        self.auth_session.get().is_some_and(|auth| auth.readonly)
    }

    pub(super) fn logout(self) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match post_json::<AuthSession, _>(&auth_logout_url(&origin), &()).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.datasets.set(Vec::new());
                    self.analysis.collections.set(Vec::new());
                    self.analysis.selected_collection.set(None);
                    self.analysis.embedding.set(None);
                    self.analysis.selected_object.set(None);
                    self.catalog.update(CatalogStore::clear);
                    self.route.page.set(WorkspacePage::Datasets);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn apply_dataset_list(self, list: DatasetList) {
        let dataset_names = list
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>();
        let available = dataset_names.iter().cloned().collect::<HashSet<_>>();
        self.open_datasets
            .update(|open| open.retain(|name| available.contains(name)));
        save_open_datasets(&self.open_datasets.get_untracked());
        self.datasets.set(dataset_names);
        self.catalog.update(|catalog| catalog.apply_list(list));
        if let Some(active_route) = self.dataset.get_untracked() {
            let replacement = self
                .catalog
                .with_untracked(|catalog| catalog.record_for_route(&active_route).cloned());
            let current = self.workspace.identity.get_untracked();
            if let Some(record) = replacement.filter(|record| {
                current.as_ref().is_none_or(|identity| {
                    identity.dataset_id != record.id
                        || identity.publication != record.publication_version
                })
            }) {
                self.workspace
                    .activate(record.id, record.publication_version, record.fingerprint);
                self.refresh_layers();
                self.refresh_features();
            }
        }
        save_catalog_expanded_paths(&self.catalog.get_untracked().expanded_paths);
    }

    pub(super) fn refresh_catalog_metadata(self) {
        let origin = self.origin.get_untracked();
        self.status.set("Refreshing image metadata…".into());
        spawn_local(async move {
            match post_json::<DatasetList, _>(&datasets_metadata_refresh_url(&origin), &()).await {
                Ok(list) => {
                    self.apply_dataset_list(list);
                    self.status.set("Image metadata refreshed".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn cache_active_tab(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        // Every tab keeps a handle to one shared decoded-source cache. Arc-backed cache clones
        // are constant time and never duplicate chunk memory.
        let chunk_cache = self.render.chunk_cache.get_value();
        let cached = DatasetWorkspaceCache {
            viewer: self.current_viewer_snapshot(),
            renderer: self.renderer.get_untracked(),
            voxel_shape: self.workspace.voxel_shape.get_untracked(),
            voxel_spacing: self.workspace.voxel_spacing.get_untracked(),
            spatial_units: self.workspace.spatial_units.get_untracked(),
            pyramid_shapes_xyz: self.workspace.pyramid_shapes_xyz.get_untracked(),
            layers: self.workspace.layers.get_untracked(),
            annotation_layers: self.annotations.layers.get_untracked(),
            annotation_instance: self.annotations.instance.get_untracked(),
            annotation_editors: self.capture_annotation_editors(),
            annotation_visibility: self.annotations.visibility.get_untracked(),
            peer_annotations: self.annotations.peers.get_untracked(),
            annotation_layer: self.annotations.layer.get_untracked(),
            annotation_styles: self.annotations.styles.get_value(),
            annotation_tool: self.annotations.tool.get_untracked(),
            label_layers: self.features.label_layers.get_untracked(),
            object_layers: self.measurements.object_layers.get_untracked(),
            measurement_tables: self.measurements.measurement_tables.get_untracked(),
            segmentations: self.features.segmentations.get_untracked(),
            tracking: self.features.tracking.get_untracked(),
            volume_focus: self.volume_focus.get_untracked(),
            volume_center_locked: self.volume_center_locked.get_untracked(),
            volume_frame: self.render.volume_cached_frame.get_value(),
            chunk_cache,
        };
        self.tab_workspaces
            .update_value(|tabs| tabs.cache(dataset, cached));
    }

    /// Restore pixels and metadata synchronously, then return the semantic state which is also
    /// reapplied after fresh metadata arrives. The cache handle is shared; tab switching neither
    /// moves nor clones decoded words.
    pub(super) fn restore_cached_tab(self, dataset: &str) -> Option<ViewerSnapshot> {
        let mut cached = None;
        self.tab_workspaces
            .update_value(|tabs| cached = tabs.take_cached(dataset));
        let cached = cached?;
        let viewer = cached.viewer.clone();
        self.renderer.set(cached.renderer);
        self.workspace.voxel_shape.set(cached.voxel_shape);
        self.workspace.voxel_spacing.set(cached.voxel_spacing);
        self.workspace.spatial_units.set(cached.spatial_units);
        self.workspace
            .pyramid_shapes_xyz
            .set(cached.pyramid_shapes_xyz);
        self.workspace.layers.set(cached.layers);
        self.restore_annotation_editors(cached.annotation_editors);
        self.annotations.instance.set(cached.annotation_instance);
        self.annotations
            .visibility
            .set(cached.annotation_visibility);
        self.annotations.peers.set(cached.peer_annotations);
        self.annotations.layers.set(cached.annotation_layers);
        self.annotations.styles.set_value(cached.annotation_styles);
        self.select_annotation_layer(cached.annotation_layer);
        self.annotations.selected.set(
            self.annotations.editor_targets.get_untracked()
                [self.annotations.editor_active.get_untracked()]
            .selected,
        );
        self.annotations.tool.set(cached.annotation_tool);
        self.features.label_layers.set(cached.label_layers);
        self.measurements.object_layers.set(cached.object_layers);
        self.measurements
            .measurement_tables
            .set(cached.measurement_tables);
        self.features.segmentations.set(cached.segmentations);
        self.features.tracking.set(cached.tracking);
        self.volume_focus.set(cached.volume_focus);
        self.volume_center_locked.set(cached.volume_center_locked);
        self.render
            .volume_cached_frame
            .set_value(cached.volume_frame);
        self.render.chunk_cache.set_value(cached.chunk_cache);
        self.dataset_layout_ready
            .set(self.workspace.voxel_shape.get_untracked().is_some());
        self.navigation_seeded
            .set_value(self.workspace.voxel_shape.get_untracked().is_some());
        Some(viewer)
    }

    pub(super) fn close_preserving_tab(self) -> bool {
        self.close_inner(true)
    }

    pub(super) fn close_inner(self, preserve_tab: bool) -> bool {
        if !preserve_tab
            && self
                .annotations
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
        if preserve_tab {
            self.cache_active_tab();
        }
        self.tab_workspaces
            .update_value(TabWorkspaceStore::cancel_restore);
        self.presentation.pending_default_view.set_value(false);
        let mask_session = self.segmentation.mask_session.get_untracked();
        let mask_dataset = self.dataset.get_untracked();
        let mask_origin = self.origin.get_untracked();
        if self.segmentation.work_area.get_untracked().is_none() {
            if let (Some(session), Some(dataset)) = (mask_session, mask_dataset) {
                spawn_local(async move {
                    let _ =
                        delete_request(&sam_mask_session_url(&mask_origin, &dataset, &session.id))
                            .await;
                });
            }
        }
        self.render
            .volume_preview_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.render.volume_preview.set_value(false);
        self.render
            .socket_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        if let Some(socket) = self.render.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.render.socket.set_value(None);
        // Scene revisions are socket-local. A close caused by switching tabs increments the
        // socket generation first, so the old socket's onclose callback deliberately cannot do
        // this cleanup for the new session.
        self.render.volume_wire_scene.set_value(None);
        self.dataset.set(None);
        self.workspace.deactivate();
        self.job_store.label_preview.set(None);
        self.presentation.movies.set(Vec::new());
        self.presentation.bookmarks.set(Vec::new());
        self.presentation.shared_views.set(Vec::new());
        self.presentation.active_bookmark.set(None);
        self.presentation.movie.set(None);
        self.presentation.movie_time.set(0.0);
        self.presentation.movie_playing.set(false);
        self.presentation.movie_frame_scene.set(None);
        self.presentation
            .preview_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.workspace.layers.set(Vec::new());
        self.select_annotation_layer(None);
        self.annotations.styles.set_value(HashMap::new());
        self.annotations.layers.set(Vec::new());
        self.annotations.instance.set("primary".into());
        self.restore_annotation_editors(Default::default());
        self.annotations.visibility.set(HashMap::new());
        self.annotations.peers.set(Vec::new());
        self.placement.overlay_states.set(HashMap::new());
        self.placement.display_markers.set(None);
        self.annotations.loading.set(false);
        self.annotations.loading_count.set(None);
        self.measurements.feature_loading.set(false);
        self.features.label_layers.set(Vec::new());
        self.clear_hovered_labels();
        self.measurements.object_layers.set(Vec::new());
        self.measurements
            .object_drawn_counts
            .set(std::array::from_fn(|_| HashMap::new()));
        self.measurements
            .object_query_generations
            .set_value(HashMap::new());
        self.measurements
            .last_plane_object_bounds
            .set_value(PerPlane::from_fn(|_| None));
        self.measurements.last_overlay_key.set_value(String::new());
        self.measurements.object_marker_cache.set_value(None);
        self.measurements.object_marker_stats.set(None);
        self.measurements.measurement_tables.set(Vec::new());
        self.features.segmentations.set(Vec::new());
        self.features.segmentation_trash.set(Vec::new());
        self.features.region_counts.set(Vec::new());
        self.annotations.roi_tables.set(Vec::new());
        self.annotations
            .dispatch(AnnotationCommand::SelectObject(None));
        self.annotations
            .dispatch(AnnotationCommand::SelectTool(AnnotationTool::Pan));
        self.annotations.dispatch(AnnotationCommand::ClearDraft);
        self.segmentation.work_areas.set(Vec::new());
        self.segmentation.work_area.set(None);
        self.segmentation
            .work_areas_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.segmentation.area_save_inflight.set(false);
        self.segmentation.area_save_dirty.set(false);
        self.segmentation.preview_after_save.set_value(false);
        self.segmentation.prompts.set(SamPromptSet {
            revision: 0,
            z: 0,
            points: Vec::new(),
            boxes: Vec::new(),
            mask_strokes: Vec::new(),
            mask_session: None,
        });
        self.segmentation.prompt_undo.set(Vec::new());
        self.segmentation.prompt_redo.set(Vec::new());
        self.segmentation.mask_session.set(None);
        self.segmentation.mask_tiles.set_value(HashMap::new());
        self.segmentation.preview.set(None);
        self.segmentation.candidate.set(0);
        self.segmentation.inference.set(false);
        self.segmentation.propagation.set(None);
        self.segmentation.propagation_preview_z.set(None);
        self.segmentation.propagation_masks.set(Vec::new());
        self.segmentation.z_start.set(0);
        self.segmentation.z_end.set(0);
        self.segmentation
            .direction
            .set(SamPropagationDirection::Both);
        self.segmentation
            .propagation_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.measurements.line_profile.set(None);
        self.measurements.proofread.set(ProofreadState::default());
        self.measurements.gate_editor.set(None);
        self.measurements.gate_polygon_draft.set(Vec::new());
        self.measurements.object_context_menu.set(None);
        self.segmentation.area_context_menu.set(None);
        self.measurements.review_undo_toast.set(None);
        self.measurements
            .profile_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.annotations.create_inflight.set_value(false);
        self.annotations.queued.set_value(Vec::new());
        self.annotations.undo.set_value(Vec::new());
        self.workspace.voxel_shape.set(None);
        self.workspace.source_revision.set(String::new());
        self.workspace.voxel_spacing.set([1.0; 3]);
        self.workspace.spatial_units.set([None, None, None]);
        self.workspace.timepoint.set(0);
        self.workspace.timepoint_count.set(1);
        self.workspace.pyramid_shapes_xyz.set(Vec::new());
        self.workspace.slice_windows.set(HashMap::new());
        self.workspace.volume_channel_exclusions.set(HashSet::new());
        self.workspace
            .volume_channel_isosurfaces
            .set(HashMap::new());
        self.annotations.landmark_pick_inflight.set(false);
        self.annotations
            .landmark_pick_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.dataset_layout_ready.set(false);
        self.navigation_seeded.set_value(false);
        self.camera.set(Camera::default());
        self.volume_focus.set([0.0; 3]);
        self.volume_center_locked.set(true);
        self.render
            .volume_lifecycle
            .update_value(ResourceLifecycle::reset);
        self.render.browser_request.set_value(None);
        self.render.volume_request_start.set_value(None);
        self.render.volume_last_presented_request.set_value(0);
        self.render.volume_input_started_ms.set_value(None);
        self.render.volume_last_presented_ms.set_value(None);
        self.render.volume_superseded_frames.set_value(0);
        self.render.volume_interactive_scale.set_value(0.25);
        self.render.volume_interaction_telemetry.set_value(None);
        self.render
            .volume_interaction_profiles
            .set_value(HashMap::new());
        self.render.volume_presented_key.set(None);
        self.render.volume_cached_frame.set_value(None);
        self.render.volume_dirty.set_value(false);
        self.render.ortho_dirty.set_value(false);
        self.render.channel_tile_dirty.set_value(false);
        self.update_busy();
        true
    }

    pub(super) fn show_jobs(self) {
        self.job_store.new_kind.set(String::new());
        self.route.page.set(WorkspacePage::Jobs);
        let selected = self
            .job_store
            .selected
            .get_untracked()
            .map(|detail| detail.summary.id);
        update_workspace_url(WorkspacePage::Jobs, None, selected.as_deref());
        self.refresh_jobs();
        if let Some(id) = selected {
            self.select_job(id);
        }
    }

    /// Apply a URL selected by browser history. Navigation methods may call the URL writer, but
    /// it detects that this route is already current and therefore cannot create a history loop.
    pub(super) fn restore_workspace_route(self, route: WorkspaceRoute) {
        self.route.restore(route.clone());
        match route.page {
            WorkspacePage::Datasets => self.route.page.set(WorkspacePage::Datasets),
            WorkspacePage::Dataset => {
                if let Some(dataset) = route.dataset {
                    self.open(dataset);
                } else {
                    self.route.page.set(WorkspacePage::Datasets);
                }
            }
            WorkspacePage::Jobs => {
                self.job_store.selected.set(None);
                self.invalidate_selected_job_request();
                self.show_jobs();
                if let Some(job) = route.job {
                    self.select_job(job);
                }
            }
            WorkspacePage::Plates => {
                self.show_plates();
                if let Some(plate) = route.plate {
                    self.open_plate(plate);
                } else {
                    self.plate.selected.set(None);
                    self.plate.selected_well.set(None);
                }
            }
            WorkspacePage::Analysis => {
                self.show_analysis();
                if let Some(collection) = route.collection {
                    self.open_collection(collection);
                } else {
                    self.analysis.selected_collection.set(None);
                }
            }
        }
    }

    pub(super) fn show_upload(self) {
        self.job_store.new_kind.set("convert".into());
        self.job_store.selected.set(None);
        self.invalidate_selected_job_request();
        self.route.page.set(WorkspacePage::Jobs);
        update_workspace_url(WorkspacePage::Jobs, None, None);
        self.refresh_jobs();
    }
}
