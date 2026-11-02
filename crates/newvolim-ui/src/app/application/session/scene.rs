//! Scene state and request authority orchestration for the active session.
use crate::api::{
    AnalysisView, GateClause, LabelInspection, MovieCamera, MovieChannelState, MovieLabelState,
    MovieLayerKind, MovieLayerState, MovieOverlayState, MovieProjection, MovieSelectedLabel3dMode,
    PerPlane, SavedChannelWindow, SavedGatePlot, SavedImageInstance, SceneSnapshot, ViewerSnapshot,
    WorkspaceView, VIEWER_SNAPSHOT_VERSION,
};
use crate::app::feature_store::Label3dMode;
use crate::app::http_client::{get_route, post_route};
use crate::app::{
    api, apply_saved_pane, effective_placement, instance_overlays, load_gate, save_gate,
    save_pane_preset, spawn_local, Camera, DatasetCommand, FeatureCommand, GateEditorState,
    HashMap, HashSet, MeasurementLut, ObjectDisplayMode, RawChunkCache, RawLabelTileCache,
    RawSourcePlanCache, Session, WorkspaceRequestIdentity,
};
use crate::lifecycle::RequestToken;
use crate::workspace_presentation::Renderer;
use leptos::prelude::*;

fn movie_label_mode(value: Label3dMode) -> MovieSelectedLabel3dMode {
    match value {
        Label3dMode::Hidden => MovieSelectedLabel3dMode::None,
        Label3dMode::Filled { .. } => MovieSelectedLabel3dMode::Filled,
        Label3dMode::Surface {
            exclude_volume_boundary: false,
            ..
        } => MovieSelectedLabel3dMode::SurfaceEdge,
        Label3dMode::Surface {
            exclude_volume_boundary: true,
            ..
        } => MovieSelectedLabel3dMode::SurfaceInner,
    }
}
fn label_mode_from_movie(value: MovieSelectedLabel3dMode) -> Label3dMode {
    match value {
        MovieSelectedLabel3dMode::None => Label3dMode::Hidden,
        MovieSelectedLabel3dMode::Filled => Label3dMode::Filled { shaded: true },
        MovieSelectedLabel3dMode::SurfaceEdge => Label3dMode::Surface {
            exclude_volume_boundary: false,
            shaded: true,
        },
        MovieSelectedLabel3dMode::SurfaceInner => Label3dMode::Surface {
            exclude_volume_boundary: true,
            shaded: true,
        },
    }
}

impl Session {
    pub(in crate::app) fn dataset_caches(
        self,
        authority: &crate::dataset_workspace::DatasetAuthority,
    ) -> Option<(RawChunkCache, RawLabelTileCache, RawSourcePlanCache)> {
        self.resource_owners()
            .try_update_datasets(|pool| pool.caches(authority))
            .flatten()
    }
    pub(in crate::app) fn dataset_caches_or_create(
        self,
        authority: crate::dataset_workspace::DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache, RawSourcePlanCache) {
        self.resource_owners()
            .try_update_datasets(|pool| pool.caches_or_create(authority))
            .expect("dataset resource pool is live")
    }
    pub(in crate::app) fn bind_dataset_resource(
        self,
        authority: crate::dataset_workspace::DatasetAuthority,
        descriptor: crate::api::DatasetImageDescriptor,
    ) {
        self.resource_owners().update_datasets(|pool| {
            let _ = pool.bind(authority, descriptor);
        });
    }
    pub(in crate::app) fn fail_workspace_request(
        self,
        identity: &WorkspaceRequestIdentity,
        message: impl ToString,
    ) {
        if self.accepts_workspace_request(identity) {
            self.fail(message.to_string());
        }
    }
    pub(in crate::app) fn annotation_write_lock(
        self,
        layer: u64,
    ) -> Option<std::rc::Rc<futures::lock::Mutex<()>>> {
        self.resource_owners().with_tabs(|owners| {
            owners
                .active()
                .map(|owner| owner.annotation_write_lock(layer))
        })
    }
    pub(in crate::app) fn begin_workspace_resource(
        self,
        kind: &'static str,
    ) -> Option<RequestToken> {
        self.resource_owners()
            .with_tabs(|owners| owners.active().map(|o| o.begin_resource_request(kind)))
    }
    pub(in crate::app) fn accepts_workspace_resource(
        self,
        identity: &WorkspaceRequestIdentity,
        kind: &'static str,
        token: RequestToken,
    ) -> bool {
        self.accepts_workspace_request(identity)
            && self.resource_owners().with_tabs(|owners| {
                owners
                    .active()
                    .is_some_and(|o| o.accepts_resource_request(kind, token))
            })
    }
    pub(in crate::app) fn refresh_annotation_snapshots(self, dataset: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        spawn_local(async move {
            let result = async {
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::AnnotationSnapshotsList,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath { dataset },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(snapshots) if self.accepts_workspace_request(&identity) => {
                    segmentation.apply(crate::app::SegmentationCommand::SnapshotsLoaded(snapshots))
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn current_scientific_scene(self) -> SceneSnapshot {
        let image_layers = self.workspace_store().layers.get_untracked();
        let channel_windows = self.workspace_store().slice_windows.get_untracked();
        let volume_exclusions = self
            .workspace_store()
            .volume_channel_exclusions
            .get_untracked();
        let volume_isosurfaces = self
            .workspace_store()
            .volume_channel_isosurfaces
            .get_untracked();
        let channels = image_layers
            .iter()
            .flat_map(|layer| {
                let source = layer.dataset_id.clone();
                let layer_key = format!("image:{}", layer.instance_id);
                let mut name_counts = HashMap::<String, usize>::new();
                for name in layer
                    .channels
                    .iter()
                    .filter_map(|channel| channel.label.as_ref())
                    .filter(|name| !name.trim().is_empty())
                {
                    *name_counts.entry(name.clone()).or_default() += 1;
                }
                let channel_windows = &channel_windows;
                let volume_exclusions = &volume_exclusions;
                let volume_isosurfaces = &volume_isosurfaces;
                layer.channels.iter().map(move |channel| {
                    let window = channel_windows
                        .get(&(layer.layer_id, channel.source_index))
                        .copied()
                        .unwrap_or([channel.window_start, channel.window_end]);
                    MovieChannelState {
                        dataset_id: source.clone(),
                        layer_key: layer_key.clone(),
                        channel_name: channel.label.clone().filter(|value| {
                            !value.trim().is_empty() && name_counts.get(value) == Some(&1)
                        }),
                        source_index_fallback: channel.source_index,
                        enabled: layer.visible && channel.enabled,
                        volume_enabled: !volume_exclusions
                            .contains(&(layer.layer_id, channel.source_index)),
                        color: channel.color_srgb.map(|value| f32::from(value) / 255.0),
                        window: [window[0] as f32, window[1] as f32],
                        opacity: channel.opacity,
                        inverted: channel.inverted,
                        rendering_mode: if volume_exclusions
                            .contains(&(layer.layer_id, channel.source_index))
                        {
                            "hidden"
                        } else if volume_isosurfaces
                            .contains_key(&(layer.layer_id, channel.source_index))
                        {
                            "isosurface"
                        } else {
                            "volume"
                        }
                        .into(),
                        isosurface_value: volume_isosurfaces
                            .get(&(layer.layer_id, channel.source_index))
                            .copied(),
                    }
                })
            })
            .collect();
        let mut layers = image_layers
            .iter()
            .map(|layer| MovieLayerState {
                stable_key: format!("image:{}", layer.instance_id),
                kind: MovieLayerKind::Image,
                source_dataset: Some(layer.dataset_id.clone()),
                source_revision: Some(layer.source_revision.clone()),
                visible: layer.visible,
                opacity: 1.0,
                style_revision: None,
                filter_revision: None,
            })
            .collect::<Vec<_>>();
        layers.extend(
            self.feature_store()
                .label_layers()
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("label:{}", layer.summary.name),
                    kind: MovieLayerKind::Label,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.measurement_store()
                .object_layers()
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("object:{}", layer.summary.name),
                    kind: MovieLayerKind::Object,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.annotation_store()
                .layers
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!(
                        "annotation:{}:{}",
                        self.annotation_store().instance.get_untracked(),
                        layer.id
                    ),
                    kind: MovieLayerKind::Annotation,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: self.annotation_store().opacity.get_untracked() as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        for (key, visible) in self.annotation_store().visibility.get_untracked() {
            if !layers.iter().any(|l| l.stable_key == key) {
                layers.push(MovieLayerState {
                    stable_key: key,
                    kind: MovieLayerKind::Annotation,
                    source_dataset: None,
                    source_revision: None,
                    visible,
                    opacity: 1.,
                    style_revision: None,
                    filter_revision: None,
                });
            }
        }
        let camera = self.presentation_store().camera().get_untracked();
        let label_styles = self
            .feature_store()
            .label_layers()
            .get_untracked()
            .into_iter()
            .map(|layer| MovieLabelState {
                stable_key: format!("label:{}", layer.summary.name),
                color_domain: layer
                    .color_domain
                    .as_ref()
                    .map(|value| value.as_str().to_owned()),
                outline: layer.outline,
                hover_outline: layer.hover_outline,
                show_fragments: layer.show_fragments,
                isolate: layer.isolate,
                toggled_only: layer.toggled_only,
                selected_ids: layer.selections().map(|value| value.id).collect(),
                selected_3d_mode: movie_label_mode(layer.selected_3d),
                all_3d_mode: movie_label_mode(layer.all_3d),
                selected_3d_color: layer.selected_3d_color,
                shade_selected_3d: layer.selected_3d.shaded(),
                shade_all_3d: layer.all_3d.shaded(),
            })
            .collect();
        SceneSnapshot {
            camera: MovieCamera {
                orientation: camera.orientation,
                focus_xyz: self.workspace_store().focus.get_untracked(),
                zoom: camera.zoom,
                projection: MovieProjection::Orthographic,
            },
            timepoint: self.workspace_store().timepoint.get_untracked(),
            channels,
            layers,
            label_styles,
            object_overlays: self.object_overlay_requests(),
            slices_xyz: self.workspace_store().focus.get_untracked(),
            depth_scale: self.dataset_runtime().depth_scale().get_untracked(),
            overlays: MovieOverlayState {
                scale_bar: false,
                scale_unit: self
                    .workspace_store()
                    .spatial_units
                    .get_untracked()
                    .into_iter()
                    .flatten()
                    .next(),
                timestamp: false,
                title: None,
            },
        }
    }

    pub(in crate::app) fn apply_movie_scene(self, scene: SceneSnapshot) {
        self.apply_scientific_scene(scene, true);
    }

    pub(in crate::app) fn apply_scientific_scene(self, scene: SceneSnapshot, movie_preview: bool) {
        if movie_preview
            && self.presentation_store().renderer().get_untracked() == Renderer::Browser
        {
            self.presentation_store()
                .apply(crate::app::PresentationCommand::RendererSelected(
                    Renderer::Server,
                ));
            self.notice.set(Some(
                "Movie preview uses the deterministic server renderer".into(),
            ));
        }
        if movie_preview {
            self.presentation_store()
                .apply(crate::app::PresentationCommand::MovieFrameEvaluated(Some(
                    scene.clone(),
                )));
        }
        self.presentation_store()
            .apply(crate::app::PresentationCommand::CameraChanged(Camera {
                orientation: scene.camera.orientation,
                zoom: scene.camera.zoom,
                roll_degrees: 0.0,
            }));
        self.workspace_store()
            .commands()
            .dispatch(DatasetCommand::FocusMoved(scene.camera.focus_xyz));
        // Explicit saved focus must survive the first image-shape response.
        self.dataset_runtime()
            .apply(crate::app::DatasetRuntimeCommand::NavigationSeeded);
        self.workspace_store()
            .commands()
            .dispatch(DatasetCommand::CrosshairMoved(
                scene
                    .camera
                    .focus_xyz
                    .map(|value| value.max(0.0).floor() as u32),
            ));
        self.dataset_runtime()
            .apply(crate::app::DatasetRuntimeCommand::DepthScaleChanged(
                scene.depth_scale,
            ));
        self.workspace_store()
            .commands()
            .dispatch(DatasetCommand::TimepointSelected(
                scene.timepoint.min(
                    self.workspace_store()
                        .timepoint_count
                        .get_untracked()
                        .saturating_sub(1),
                ),
            ));
        let mut layers = self.workspace_store().layers.get_untracked();
        {
            for layer in layers.iter_mut() {
                let source = layer.dataset_id.as_str();
                let layer_key = format!("image:{}", layer.instance_id);
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == layer_key)
                {
                    layer.visible = state.visible;
                }
                for channel in &mut layer.channels {
                    if let Some(state) = scene.channels.iter().find(|state| {
                        state.dataset_id == source
                            && state.layer_key == layer_key
                            && match (&state.channel_name, &channel.label) {
                                (Some(left), Some(right)) => left == right,
                                _ => state.source_index_fallback == channel.source_index,
                            }
                    }) {
                        channel.enabled = state.enabled;
                        channel.color_srgb = state
                            .color
                            .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8);
                        channel.window_start = f64::from(state.window[0]);
                        channel.window_end = f64::from(state.window[1]);
                        channel.opacity = state.opacity;
                        channel.inverted = state.inverted;
                    }
                }
            }
        }
        self.workspace_store().image_layers_loaded(layers);
        let mut exclusions = HashSet::new();
        let mut isosurfaces = HashMap::new();
        let mut applied_windows = Vec::new();
        for layer in self.workspace_store().layers.get_untracked().iter() {
            let source = layer.dataset_id.as_str();
            let layer_key = format!("image:{}", layer.instance_id);
            for channel in &layer.channels {
                if let Some(state) = scene.channels.iter().find(|state| {
                    state.dataset_id == source
                        && state.layer_key == layer_key
                        && match (&state.channel_name, &channel.label) {
                            (Some(left), Some(right)) => left == right,
                            _ => state.source_index_fallback == channel.source_index,
                        }
                }) {
                    applied_windows.push((
                        (layer.layer_id, channel.source_index),
                        [f64::from(state.window[0]), f64::from(state.window[1])],
                    ));
                    if !state.volume_enabled {
                        exclusions.insert((layer.layer_id, channel.source_index));
                    } else if state.rendering_mode == "isosurface" {
                        isosurfaces.insert(
                            (layer.layer_id, channel.source_index),
                            state
                                .isosurface_value
                                .unwrap_or_else(|| (state.window[0] + state.window[1]) * 0.5),
                        );
                    }
                }
            }
        }
        self.workspace_store()
            .slice_windows_extended(applied_windows);
        self.workspace_store()
            .volume_rendering_restored(exclusions, isosurfaces);
        for layer in self.feature_store().label_layers().get_untracked() {
            let mut presentation = layer.clone().into_domains().2;
            if let Some(state) = scene
                .layers
                .iter()
                .find(|state| state.stable_key == format!("label:{}", layer.summary.name))
            {
                presentation.visible = state.visible;
                presentation.opacity = f64::from(state.opacity);
            }
            if let Some(style) = scene
                .label_styles
                .iter()
                .find(|style| style.stable_key == format!("label:{}", layer.summary.name))
            {
                presentation.color_domain = style
                    .color_domain
                    .as_deref()
                    .and_then(|value| ngff_label_map::DomainId::new(value.to_owned()).ok());
                presentation.outline = style.outline;
                presentation.hover_outline = style.hover_outline;
                presentation.show_fragments = style.show_fragments;
                presentation.isolate = style.isolate;
                presentation.toggled_only = style.toggled_only;
                let mut selected = style
                    .selected_ids
                    .iter()
                    .copied()
                    .map(|id| LabelInspection {
                        id,
                        name: None,
                        acronym: None,
                        fragment: None,
                        segment_map_revision: None,
                        stored_entity: None,
                        display_entity: None,
                        related_entities: Default::default(),
                    })
                    .collect::<Vec<_>>();
                let selected_primary = selected.pop();
                self.dispatch_feature(FeatureCommand::LabelSelectionChanged {
                    layer: layer.id().clone(),
                    selected: selected_primary,
                    additional: selected,
                });
                presentation.selected_3d = label_mode_from_movie(style.selected_3d_mode)
                    .with_shading(style.shade_selected_3d);
                presentation.all_3d =
                    label_mode_from_movie(style.all_3d_mode).with_shading(style.shade_all_3d);
                presentation.selected_3d_color = style.selected_3d_color;
            }
            self.dispatch_feature(FeatureCommand::LabelPresentationChanged {
                layer: layer.id().clone(),
                value: presentation,
            });
        }
        for layer in self.measurement_store().object_layers().get_untracked() {
            let mut presentation = layer.clone().into_domains().2;
            if let Some(state) = scene
                .layers
                .iter()
                .find(|state| state.stable_key == format!("object:{}", layer.summary.name))
            {
                presentation.visible = state.visible;
                presentation.opacity = f64::from(state.opacity);
            }
            if let Some(overlay) = scene
                .object_overlays
                .iter()
                .find(|overlay| overlay.name == layer.summary.name)
            {
                presentation.color = overlay.color;
                presentation.opacity = f64::from(overlay.opacity);
                presentation.size_by = overlay.size_by;
                presentation.color_by = overlay.color_by;
                presentation.categorical = overlay.categorical;
                presentation.display_mode = if overlay.toggled_only {
                    ObjectDisplayMode::Toggled
                } else {
                    ObjectDisplayMode::All
                };
                if let Some(radius) = overlay.radius_pixels {
                    presentation.size =
                        f64::from(radius) * 2.0 / window().device_pixel_ratio().max(0.5);
                }
                presentation.filters.fill(None);
                if let Some(gate) = overlay.gate.as_ref() {
                    for clause in &gate.all {
                        if let GateClause::Range { range } = clause {
                            if let Some(index) = layer
                                .summary
                                .columns
                                .iter()
                                .position(|column| column.name == range.column)
                            {
                                presentation.filters[index] = Some([range.min, range.max]);
                            }
                        }
                    }
                }
            }
            self.dispatch_feature(FeatureCommand::ObjectPresentationChanged {
                layer: layer.id().clone(),
                value: presentation,
            });
        }
        self.annotation_store().restore_visibility(
            scene
                .layers
                .iter()
                .filter(|l| l.kind == MovieLayerKind::Annotation)
                .map(|l| {
                    let key = match l.stable_key.strip_prefix("annotation:") {
                        Some(id) if !id.contains(':') => format!("annotation:primary:{id}"),
                        _ => l.stable_key.clone(),
                    };
                    (key, l.visible)
                })
                .collect(),
        );
        for layer in self.annotation_store().layers.get_untracked() {
            if let Some(state) = scene.layers.iter().find(|state| {
                state.stable_key
                    == format!(
                        "annotation:{}:{}",
                        self.annotation_store().instance.get_untracked(),
                        layer.id
                    )
                    || (self.annotation_store().instance.get_untracked() == "primary"
                        && state.stable_key == format!("annotation:{}", layer.id))
            }) {
                self.annotation_store()
                    .change_layer_visibility(layer.id, state.visible);
            }
        }
        self.measurement_store()
            .apply(crate::app::MeasurementCommand::FeatureGenerationChanged);
        self.dataset_runtime()
            .apply(crate::app::DatasetRuntimeCommand::TilesInvalidated);
        if movie_preview {
            self.request_volume();
        } else {
            self.sync_image_display_state();
        }
    }

    pub(in crate::app) fn frame_movie_scene(self) -> Option<SceneSnapshot> {
        self.presentation_store().movie().get_untracked()?;
        if self.presentation_store().movie_playing().get_untracked() {
            return self
                .presentation_store()
                .movie_frame_scene()
                .get_untracked();
        }
        let mut current = self.current_scientific_scene();
        if let Some(evaluated) = self
            .presentation_store()
            .movie_frame_scene()
            .get_untracked()
        {
            current.overlays = evaluated.overlays;
        }
        Some(current)
    }

    /// A volume-only display override. Hiding intensity must not mutate image layer visibility,
    /// because those same layers still feed the linked 2D panes.
    pub(in crate::app) fn frame_volume_scene(self) -> Option<SceneSnapshot> {
        let visible = self
            .presentation_store()
            .image_volume_visible()
            .get_untracked();
        // A volume request always carries its complete display recipe. This keeps per-client LUT
        // and 3D inclusion state attached to the frame instead of depending on mutable server
        // session state shared with slice requests or other clients.
        let mut scene = self
            .frame_movie_scene()
            .unwrap_or_else(|| self.current_scientific_scene());
        if !visible {
            for channel in &mut scene.channels {
                channel.enabled = false;
            }
        }
        Some(scene)
    }

    pub(in crate::app) fn refresh_movies(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let presentation = self.presentation_store();
        spawn_local(async move {
            let result = async {
                let target = api::route_target::<newvolim_api_contracts::endpoints::MoviesList>(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(movies) if self.accepts_workspace_request(&identity) => {
                    presentation.apply(crate::app::PresentationCommand::MoviesLoaded(movies))
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn current_viewer_snapshot(self) -> ViewerSnapshot {
        let analysis =
            if let Some(profile) = self.measurement_store().line_profile().get_untracked() {
                Some(AnalysisView::LineProfile {
                    plane: profile.plane,
                    line: profile.line,
                    level: profile.level,
                    normalize: self.measurement_store().profile_normalize().get_untracked(),
                })
            } else {
                self.measurement_store()
                    .gate_editor()
                    .get_untracked()
                    .map(|editor| {
                        let (plot, x, y, color) = match editor.plot {
                            crate::app::GatePlotSpec::Histogram { x } => {
                                (SavedGatePlot::Histogram, x, None, None)
                            }
                            crate::app::GatePlotSpec::Scatter { x, y, color } => {
                                (SavedGatePlot::Scatter, x, Some(y), color)
                            }
                        };
                        AnalysisView::Gate {
                            object_table: editor.object_name,
                            plot,
                            x,
                            y,
                            color,
                            gate: save_gate(&editor.gate),
                        }
                    })
            };
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            instance_overlays: self.instance_overlay_requests(),
            scene: self.current_scientific_scene(),
            workspace: WorkspaceView {
                pane_preset: self
                    .presentation_store()
                    .unavailable_pane()
                    .get_untracked()
                    .unwrap_or_else(|| {
                        save_pane_preset(
                            self.presentation_store().pane_preset().get_untracked(),
                            self.presentation_store().view_mode().get_untracked(),
                            self.presentation_store().restored_pane(),
                        )
                    }),
                zoom_2d: {
                    let zoom = self.workspace_store().zoom_2d.get_untracked();
                    [zoom.xy, zoom.xz, zoom.yz]
                },
                analysis_split_ratio: self
                    .presentation_store()
                    .analysis_split_ratio()
                    .get_untracked(),
                grid_split_ratio: self.presentation_store().grid_split_ratio().get_untracked(),
                centered_2d_zoom: self.presentation_store().centered_2d_zoom().get_untracked(),
                image_volume_visible: self
                    .presentation_store()
                    .image_volume_visible()
                    .get_untracked(),
                time_selection_policy: self
                    .dataset_runtime()
                    .time_selection_policy()
                    .get_untracked(),
            },
            slice_channel_windows: {
                let windows = self.workspace_store().slice_windows.get_untracked();
                self.workspace_store()
                    .layers
                    .get_untracked()
                    .iter()
                    .flat_map(|layer| {
                        let dataset_id = layer.dataset_id.clone();
                        let layer_key = format!("image:{}", layer.instance_id);
                        let windows = &windows;
                        layer.channels.iter().filter_map(move |channel| {
                            windows
                                .get(&(layer.layer_id, channel.source_index))
                                .map(|window| SavedChannelWindow {
                                    dataset_id: dataset_id.clone(),
                                    layer_key: layer_key.clone(),
                                    channel_name: channel
                                        .label
                                        .clone()
                                        .filter(|value| !value.trim().is_empty()),
                                    source_index_fallback: channel.source_index,
                                    window: *window,
                                })
                        })
                    })
                    .collect()
            },
            image_instances: self
                .workspace_store()
                .layers
                .get_untracked()
                .into_iter()
                .map(|layer| {
                    let pose = effective_placement(&layer);
                    SavedImageInstance {
                        instance_id: layer.instance_id,
                        dataset_id: layer.dataset_id,
                        source_revision: layer.source_revision,
                        visible: layer.visible,
                        translation_xyz: layer.transform.translation,
                        placement: Some(pose),
                    }
                })
                .collect(),
            analysis,
        }
    }

    pub(in crate::app) fn apply_viewer_snapshot(self, snapshot: ViewerSnapshot) {
        if !snapshot.image_instances.is_empty()
            && !self.viewer_snapshot_images_match(&snapshot.image_instances)
        {
            self.reconcile_viewer_snapshot_images(snapshot);
            return;
        }
        self.placement_store()
            .apply(crate::app::PlacementCommand::OverlaySelectionsLoaded(
                snapshot
                    .instance_overlays
                    .iter()
                    .map(|o| {
                        (
                            o.instance_id.clone(),
                            instance_overlays::SourceOverlaySelection {
                                labels: o.labels.iter().map(|l| l.name.clone()).collect(),
                                objects: o.objects.iter().map(|l| l.name.clone()).collect(),
                                opacity: o
                                    .labels
                                    .first()
                                    .map(|l| l.opacity)
                                    .or_else(|| o.objects.first().map(|l| l.opacity))
                                    .unwrap_or(0.5),
                            },
                        )
                    })
                    .collect(),
            ));
        self.placement_store()
            .apply(crate::app::PlacementCommand::OverlayRevisionAdvanced);
        let available_channels = self
            .workspace_store()
            .layers
            .get_untracked()
            .iter()
            .map(|layer| layer.channels.len())
            .sum::<usize>();
        let applied_channels = snapshot
            .scene
            .channels
            .iter()
            .filter(|saved| {
                self.workspace_store()
                    .layers
                    .get_untracked()
                    .iter()
                    .any(|layer| {
                        layer.dataset_id == saved.dataset_id
                            && format!("image:{}", layer.instance_id) == saved.layer_key
                            && layer.channels.iter().any(|channel| {
                                match (&saved.channel_name, &channel.label) {
                                    (Some(left), Some(right)) => left == right,
                                    _ => saved.source_index_fallback == channel.source_index,
                                }
                            })
                    })
            })
            .count();
        let mut warnings = Vec::new();
        for saved in &snapshot.image_instances {
            if let Some(current) = self
                .workspace_store()
                .layers
                .get_untracked()
                .into_iter()
                .find(|layer| layer.instance_id == saved.instance_id)
            {
                if current.source_revision != saved.source_revision {
                    warnings.push(format!(
                        "{} changed since this view was saved",
                        saved.dataset_id
                    ));
                }
            }
        }
        if applied_channels < snapshot.scene.channels.len() {
            warnings.push(format!(
                "{} saved channel(s) are no longer present",
                snapshot.scene.channels.len() - applied_channels
            ));
        }
        if available_channels == 0 {
            warnings.push("dataset channel metadata is unavailable".into());
        }
        self.workspace_store().zoom_restored(PerPlane {
            xy: snapshot.workspace.zoom_2d[0],
            xz: snapshot.workspace.zoom_2d[1],
            yz: snapshot.workspace.zoom_2d[2],
        });
        self.presentation_store()
            .apply(crate::app::PresentationCommand::AnalysisSplitResized(
                snapshot.workspace.analysis_split_ratio.clamp(0.2, 0.8),
            ));
        self.presentation_store()
            .apply(crate::app::PresentationCommand::GridSplitResized(
                snapshot
                    .workspace
                    .grid_split_ratio
                    .map(|v| v.clamp(0.2, 0.8)),
            ));
        self.presentation_store()
            .apply(crate::app::PresentationCommand::CenteredZoomChanged(
                snapshot.workspace.centered_2d_zoom,
            ));
        self.presentation_store().apply(
            crate::app::PresentationCommand::ImageVolumeVisibilityChanged(
                snapshot.workspace.image_volume_visible,
            ),
        );
        self.dataset_runtime().apply(
            crate::app::DatasetRuntimeCommand::TimeSelectionPolicyChanged(
                snapshot.workspace.time_selection_policy,
            ),
        );
        let saved_windows = snapshot.slice_channel_windows.clone();
        let mut restored_windows = Vec::new();
        for layer in self.workspace_store().layers.get_untracked().iter() {
            for channel in &layer.channels {
                if let Some(saved) = saved_windows.iter().find(|saved| {
                    saved.dataset_id == layer.dataset_id
                        && saved.layer_key == format!("image:{}", layer.instance_id)
                        && match (&saved.channel_name, &channel.label) {
                            (Some(left), Some(right)) => left == right,
                            _ => saved.source_index_fallback == channel.source_index,
                        }
                }) {
                    restored_windows.push(((layer.layer_id, channel.source_index), saved.window));
                }
            }
        }
        self.workspace_store()
            .slice_windows_extended(restored_windows);
        apply_saved_pane(self, snapshot.workspace.pane_preset);
        if let Some(shape) = self.workspace_store().voxel_shape.get_untracked() {
            self.constrain_layout_to_shape(shape);
        }
        self.apply_scientific_scene(snapshot.scene, false);
        match snapshot.analysis {
            Some(AnalysisView::LineProfile {
                plane,
                line,
                level,
                normalize,
            }) => {
                if crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Pane(
                    crate::ui_capabilities::PaneCapability::TwoDProfile,
                )) {
                    self.measurement_store()
                        .apply(crate::app::MeasurementCommand::Profile(
                            crate::app::ProfileTransition::NormalizeSet(normalize),
                        ));
                    self.request_line_profile(plane, line, level);
                } else {
                    warnings
                        .push("saved line-profile adapter is not included in this build".into());
                }
            }
            Some(AnalysisView::Gate {
                object_table,
                plot,
                x,
                y,
                color,
                gate,
            }) => {
                if !crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Pane(
                    crate::ui_capabilities::PaneCapability::TwoDGate,
                )) {
                    warnings.push("saved gate adapter is not included in this build".into());
                } else if self
                    .measurement_store()
                    .object_layers()
                    .get_untracked()
                    .iter()
                    .any(|layer| layer.summary.name == object_table)
                {
                    let plot = match plot {
                        SavedGatePlot::Histogram => Some(crate::app::GatePlotSpec::Histogram { x }),
                        SavedGatePlot::Scatter => {
                            y.map(|y| crate::app::GatePlotSpec::Scatter { x, y, color })
                        }
                    };
                    if let Some(plot) = plot {
                        self.measurement_store()
                            .apply(crate::app::MeasurementCommand::Gate(
                                crate::app::GateTransition::Open(GateEditorState {
                                    object_name: object_table,
                                    plot,
                                    lut: MeasurementLut::default(),
                                    gate: load_gate(gate),
                                    response: None,
                                    loading: true,
                                    error: None,
                                }),
                            ));
                        self.request_gate_plot();
                    } else {
                        warnings.push("saved scatter gate has no Y axis".into());
                    }
                } else {
                    warnings.push("saved gate object table is no longer present".into());
                }
            }
            None => {}
        }
        self.relayout();
        // A restored view already supplies its final layout/navigation. Tiled
        // comparisons can render without a bootstrap Orthogonal socket reply,
        // so that legacy reply must not be the only way to reveal the layout.
        if self.workspace_store().voxel_shape.get_untracked().is_some() {
            let restored_identity = self.workspace_request_identity();
            let runtime = self.dataset_runtime();
            request_animation_frame(move || {
                if restored_identity
                    .as_ref()
                    .is_some_and(|identity| self.accepts_workspace_request(identity))
                {
                    self.layout_tick.update(|tick| *tick += 1);
                    runtime.apply(crate::app::DatasetRuntimeCommand::LayoutReadinessChanged(
                        true,
                    ));
                }
            });
        }
        let suffix = if warnings.is_empty() {
            String::new()
        } else {
            format!("; {}", warnings.join("; "))
        };
        self.status.set(format!(
            "Applied shared view ({applied_channels} channel settings){suffix}"
        ));
    }

    pub(in crate::app) fn viewer_snapshot_images_match(
        self,
        wanted: &[SavedImageInstance],
    ) -> bool {
        let current = self.workspace_store().layers.get_untracked();
        current.len() == wanted.len()
            && current.iter().zip(wanted).all(|(current, wanted)| {
                current.instance_id == wanted.instance_id
                    && current.dataset_id == wanted.dataset_id
                    && current.source_revision == wanted.source_revision
                    && current.visible == wanted.visible
                    && wanted
                        .placement_for_source_origin(current.source_transform.translation)
                        .is_ok_and(|pose| effective_placement(current) == pose)
            })
    }

    /// Reconstruct image peers before applying channel/camera state. This intentionally uses the
    /// same public layer endpoints as direct UI actions, keeping one mutation path and ensuring
    /// the server renderer and every 2D tile route see the same ordered scene.
    pub(in crate::app) fn reconcile_viewer_snapshot_images(self, snapshot: ViewerSnapshot) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let commands = self.workspace_store().commands();
        self.status
            .set("Validating comparison sources and restoring placement…".into());
        spawn_local(async move {
            let result = async {
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::DisplayComparisonRestore,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                post_route(&target, &snapshot).await
            }
            .await;
            match result {
                Ok(layers) if self.accepts_workspace_request(&identity) => {
                    commands.dispatch(DatasetCommand::ImageLayersLoaded(layers));
                    self.refresh_peer_annotations();
                    self.apply_viewer_snapshot(snapshot);
                }
                Ok(_) => {}
                Err(e) if self.accepts_workspace_request(&identity) => self.fail(e.to_string()),
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn try_apply_pending_shared_view(self) {
        if self.measurement_store().feature_loading().get_untracked()
            || self.workspace_store().layers.get_untracked().is_empty()
        {
            return;
        }
        let Some(shared) = self.presentation_store().pending_shared_view() else {
            return;
        };
        if self.dataset.get_untracked().as_deref() != Some(shared.dataset_id.as_str()) {
            return;
        }
        self.presentation_store()
            .apply(crate::app::PresentationCommand::SharedViewStaged(None));
        self.presentation_store()
            .apply(crate::app::PresentationCommand::DefaultViewPending(false));
        self.apply_viewer_snapshot(shared.snapshot);
    }

    pub(in crate::app) fn workspace_request_identity(self) -> Option<WorkspaceRequestIdentity> {
        let route_name = self.dataset.get_untracked()?;
        let (tab_id, owner_token) = self.resource_owners().with_tabs(|owners| {
            let owner = owners.active()?;
            if !owner.authority_current() {
                return None;
            }
            Some((owner.id.clone(), owner.request_token()))
        })?;
        Some(WorkspaceRequestIdentity {
            connection_generation: self.request_authority().connection_generation(),
            origin: self.origin.get_untracked(),
            route_name,
            workspace: self.workspace_store().identity.get_untracked()?,
            tab_id,
            owner_token,
        })
    }

    pub(in crate::app) fn accepts_workspace_request(
        self,
        identity: &WorkspaceRequestIdentity,
    ) -> bool {
        connection_epoch_matches(
            self.request_authority().connection_generation(),
            identity.connection_generation,
        ) && self.origin.get_untracked() == identity.origin
            && self.dataset.get_untracked().as_deref() == Some(identity.route_name.as_str())
            && self.workspace_store().identity.get_untracked().as_ref() == Some(&identity.workspace)
            && self.resource_owners().with_tabs(|owners| {
                owners
                    .active()
                    .is_some_and(|owner| owner.accepts(&identity.tab_id, &identity.owner_token))
            })
    }

    pub(in crate::app) fn accepts_workspace_metadata(
        &self,
        identity: &WorkspaceRequestIdentity,
    ) -> bool {
        let Some(active) = self.workspace_store().identity.get_untracked() else {
            return false;
        };
        connection_epoch_matches(
            self.request_authority().connection_generation(),
            identity.connection_generation,
        ) && self.origin.get_untracked() == identity.origin
            && self.dataset.get_untracked().as_deref() == Some(identity.route_name.as_str())
            && active.token == identity.workspace.token
            && active.dataset_id == identity.workspace.dataset_id
            && active.publication == identity.workspace.publication
            && self.resource_owners().with_tabs(|owners| {
                owners
                    .active()
                    .is_some_and(|owner| owner.accepts(&identity.tab_id, &identity.owner_token))
            })
    }
}

fn connection_epoch_matches(current: u64, captured: u64) -> bool {
    current == captured
}

#[cfg(test)]
mod request_authority_tests {
    use crate::app::connection_epoch_matches;
    #[test]
    fn reconnect_rejects_prior_epoch_even_for_same_origin() {
        assert!(connection_epoch_matches(9, 9));
        assert!(!connection_epoch_matches(10, 9));
    }
}
