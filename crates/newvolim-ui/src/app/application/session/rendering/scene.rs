//! Scene state and request authority orchestration for the active session.
//! Part of the rendering feature boundary.
use super::Session;
use crate::app::core::{camera::Camera, workspace_request::WorkspaceRequestIdentity};
use crate::app::features::annotations::placement::effective_placement;
use crate::app::services::feature_store::{LabelCommand, ObjectCommand, ProofreadCommand};
use crate::app::services::measurement_store::{decode_gate, encode_gate};
use crate::app::services::placement_store::SourceOverlaySelection;
use crate::app::services::presentation_store::{encode_pane_preset, PresentationCommand};
use crate::dataset_workspace::DatasetCommand;
use crate::label_presentation::Label3dMode;
use crate::measurement_gate::{GateEditorState, MeasurementLut, ObjectDisplayMode};
use crate::ui_capabilities::{project_persisted, CapabilityProjection, UiCapability};
use crate::workspace_presentation::{Renderer, ViewMode};
use leptos::prelude::*;
use newvolim_protocol::{
    AnalysisView, GateClause, LabelInspection, MovieCamera, MovieChannelState, MovieLabelState,
    MovieLayerKind, MovieLayerState, MovieOverlayState, MovieProjection, MovieSelectedLabel3dMode,
    PerPlane, SavedChannelWindow, SavedGatePlot, SavedImageInstance, SceneSnapshot, ViewerSnapshot,
    WorkspaceView, VIEWER_SNAPSHOT_VERSION,
};
use std::collections::{HashMap, HashSet};

fn apply_saved_pane(session: Session, saved: newvolim_protocol::PersistedUiCapability) {
    match project_persisted(saved.clone()) {
        CapabilityProjection::Available(spec) => {
            let UiCapability::Pane(pane) = spec.capability else {
                return;
            };
            session.set_pane_preset(pane);
            session
                .resources
                .presentation()
                .apply(PresentationCommand::RestoredPaneSelected(saved.clone()));
            match saved
                .settings
                .get("viewMode")
                .and_then(|value| value.as_str())
            {
                Some("xz") => session.set_view_mode(ViewMode::Xz),
                Some("yz") => session.set_view_mode(ViewMode::Yz),
                Some("volume") => session.set_view_mode(ViewMode::Volume),
                Some("xy") => session.set_view_mode(ViewMode::Xy),
                _ => {}
            }
        }
        CapabilityProjection::Unavailable { persisted, .. } => session
            .resources
            .presentation()
            .apply(PresentationCommand::UnavailablePaneSelected(Some(
                persisted,
            ))),
    }
}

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
    pub(in crate::app) fn fail_workspace_request(
        self,
        identity: &WorkspaceRequestIdentity,
        message: impl ToString,
    ) {
        if self.workspace_requests.accepts(identity) {
            self.fail(message.to_string());
        }
    }
    pub(in crate::app) fn refresh_annotation_snapshots(self, dataset: String) {
        self.annotation_mutations.refresh_snapshots(dataset);
    }

    pub(in crate::app) fn current_scientific_scene(self) -> SceneSnapshot {
        let image_layers = self.resources.workspace().layers.get_untracked();
        let channel_windows = self.resources.workspace().slice_windows.get_untracked();
        let volume_exclusions = self
            .resources
            .workspace()
            .volume_channel_exclusions
            .get_untracked();
        let volume_isosurfaces = self
            .resources
            .workspace()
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
                mesh_style: None,
                source_dataset: Some(layer.dataset_id.clone()),
                source_revision: Some(layer.source_revision.clone()),
                visible: layer.visible,
                opacity: 1.0,
                style_revision: None,
                filter_revision: None,
            })
            .collect::<Vec<_>>();
        layers.extend(
            self.resources
                .features()
                .label_layers()
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("label:{}", layer.summary.name),
                    kind: MovieLayerKind::Label,
                mesh_style: None,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.resources
                .measurements()
                .object_layers()
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("object:{}", layer.summary.name),
                    kind: MovieLayerKind::Object,
                mesh_style: None,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.resources
                .annotations()
                .layers
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!(
                        "annotation:{}:{}",
                        self.resources.annotations().instance.get_untracked(),
                        layer.id
                    ),
                    kind: MovieLayerKind::Annotation,
                mesh_style: None,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: self.resources.annotations().opacity.get_untracked() as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        for (key, visible) in self.resources.annotations().visibility.get_untracked() {
            if !layers.iter().any(|l| l.stable_key == key) {
                layers.push(MovieLayerState {
                    stable_key: key,
                    kind: MovieLayerKind::Annotation,
                mesh_style: None,
                    source_dataset: None,
                    source_revision: None,
                    visible,
                    opacity: 1.,
                    style_revision: None,
                    filter_revision: None,
                });
            }
        }
        let camera = self.resources.presentation().camera().get_untracked();
        let label_styles = self
            .resources
            .features()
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
        layers.extend(self.surface_controller().snapshot_states());
        SceneSnapshot {
            camera: MovieCamera {
                orientation: camera.orientation,
                focus_xyz: self.resources.workspace().focus.get_untracked(),
                zoom: camera.zoom,
                projection: MovieProjection::Orthographic,
            },
            timepoint: self.resources.workspace().timepoint.get_untracked(),
            channels,
            layers,
            label_styles,
            object_overlays: self.object_overlay_requests(),
            slices_xyz: self.resources.workspace().focus.get_untracked(),
            depth_scale: self.resources.runtime().depth_scale().get_untracked(),
            overlays: MovieOverlayState {
                scale_bar: false,
                scale_unit: self
                    .resources
                    .workspace()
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
        self.surface_controller().restore_states(&scene.layers);
        if movie_preview
            && self.resources.presentation().renderer().get_untracked() == Renderer::Browser
        {
            self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::RendererSelected(
                    Renderer::Server,
                ),
            );
            self.shell.notice(Some(
                "Movie preview uses the deterministic server renderer".into(),
            ));
        }
        if movie_preview {
            self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::MovieFrameEvaluated(
                    Some(scene.clone()),
                ),
            );
        }
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::CameraChanged(Camera {
                orientation: scene.camera.orientation,
                zoom: scene.camera.zoom,
                roll_degrees: 0.0,
            }),
        );
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::NavigationMoved {
                focus: scene.camera.focus_xyz,
                crosshair: scene
                    .camera
                    .focus_xyz
                    .map(|value| value.max(0.0).floor() as u32),
            });
        // Explicit saved focus must survive the first image-shape response.
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::NavigationSeeded,
        );
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::DepthScaleChanged(
                scene.depth_scale,
            ),
        );
        self.resources
            .workspace()
            .commands()
            .dispatch(DatasetCommand::TimepointSelected(
                scene.timepoint.min(
                    self.resources
                        .workspace()
                        .timepoint_count
                        .get_untracked()
                        .saturating_sub(1),
                ),
            ));
        let mut layers = self.resources.workspace().layers.get_untracked();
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
        self.resources.workspace().image_layers_loaded(layers);
        let mut exclusions = HashSet::new();
        let mut isosurfaces = HashMap::new();
        let mut applied_windows = Vec::new();
        for layer in self.resources.workspace().layers.get_untracked().iter() {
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
        self.resources
            .workspace()
            .slice_windows_extended(applied_windows);
        self.resources
            .workspace()
            .volume_rendering_restored(exclusions, isosurfaces);
        for layer in self.resources.features().label_layers().get_untracked() {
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
                presentation.color_domain = style.color_domain.as_deref().and_then(|value| {
                    crate::label_map_compat::DomainId::new(value.to_owned()).ok()
                });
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
                self.dispatch_proofread(ProofreadCommand::SelectionChanged {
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
            self.dispatch_label(LabelCommand::PresentationChanged {
                layer: layer.id().clone(),
                value: presentation,
            });
        }
        for layer in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
        {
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
                presentation.size_by = overlay
                    .size_by
                    .and_then(|index| usize::try_from(index).ok());
                presentation.color_by = overlay
                    .color_by
                    .and_then(|index| usize::try_from(index).ok());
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
            self.dispatch_object(ObjectCommand::PresentationChanged {
                layer: layer.id().clone(),
                value: presentation,
            });
        }
        self.resources.annotations().restore_visibility(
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
        for layer in self.resources.annotations().layers.get_untracked() {
            if let Some(state) = scene.layers.iter().find(|state| {
                state.stable_key
                    == format!(
                        "annotation:{}:{}",
                        self.resources.annotations().instance.get_untracked(),
                        layer.id
                    )
                    || (self.resources.annotations().instance.get_untracked() == "primary"
                        && state.stable_key == format!("annotation:{}", layer.id))
            }) {
                self.resources
                    .annotations()
                    .change_layer_visibility(layer.id, state.visible);
            }
        }
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::FeatureGenerationChanged,
        );
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated,
        );
        if movie_preview {
            self.request_volume();
        } else {
            self.sync_image_display_state();
        }
    }

    pub(in crate::app) fn frame_movie_scene(self) -> Option<SceneSnapshot> {
        self.resources.presentation().movie().get_untracked()?;
        if self
            .resources
            .presentation()
            .movie_playing()
            .get_untracked()
        {
            return self
                .resources
                .presentation()
                .movie_frame_scene()
                .get_untracked();
        }
        let mut current = self.current_scientific_scene();
        if let Some(evaluated) = self
            .resources
            .presentation()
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
            .resources
            .presentation()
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

    pub(in crate::app) fn current_viewer_snapshot(self) -> ViewerSnapshot {
        let analysis =
            if let Some(profile) = self.resources.measurements().line_profile().get_untracked() {
                Some(AnalysisView::LineProfile {
                    plane: profile.plane,
                    line: profile.line,
                    level: profile.level,
                    normalize: self
                        .resources
                        .measurements()
                        .profile_normalize()
                        .get_untracked(),
                })
            } else {
                self.resources
                    .measurements()
                    .gate_editor()
                    .get_untracked()
                    .map(|editor| {
                        let (plot, x, y, color) = match editor.plot {
                            crate::measurement_gate::GatePlotSpec::Histogram { x } => {
                                (SavedGatePlot::Histogram, x, None, None)
                            }
                            crate::measurement_gate::GatePlotSpec::Scatter { x, y, color } => {
                                (SavedGatePlot::Scatter, x, Some(y), color)
                            }
                        };
                        AnalysisView::Gate {
                            object_table: editor.object_name,
                            plot,
                            x,
                            y,
                            color,
                            gate: encode_gate(&editor.gate),
                        }
                    })
            };
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            instance_overlays: self.instance_overlay_requests(),
            scene: self.current_scientific_scene(),
            workspace: WorkspaceView {
                pane_preset: self
                    .resources
                    .presentation()
                    .unavailable_pane()
                    .get_untracked()
                    .unwrap_or_else(|| {
                        encode_pane_preset(
                            self.resources.presentation().pane_preset().get_untracked(),
                            self.resources.presentation().view_mode().get_untracked(),
                            self.resources.presentation().restored_pane(),
                        )
                    }),
                zoom_2d: {
                    let zoom = self.resources.workspace().zoom_2d.get_untracked();
                    [zoom.xy, zoom.xz, zoom.yz]
                },
                analysis_split_ratio: self
                    .resources
                    .presentation()
                    .analysis_split_ratio()
                    .get_untracked(),
                grid_split_ratio: self
                    .resources
                    .presentation()
                    .grid_split_ratio()
                    .get_untracked(),
                centered_2d_zoom: self
                    .resources
                    .presentation()
                    .centered_2d_zoom()
                    .get_untracked(),
                image_volume_visible: self
                    .resources
                    .presentation()
                    .image_volume_visible()
                    .get_untracked(),
                time_selection_policy: self
                    .resources
                    .runtime()
                    .time_selection_policy()
                    .get_untracked(),
                pane_slots: self.resources.presentation().pane_slots().get_untracked(),
                plane_bookmarks: self.resources.presentation().plane_bookmarks().get_untracked(),
                linked_cursor: self.resources.presentation().linked_cursor().get_untracked(),
            },
            slice_channel_windows: {
                let windows = self.resources.workspace().slice_windows.get_untracked();
                self.resources
                    .workspace()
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
                .resources
                .workspace()
                .layers
                .get_untracked()
                .into_iter()
                .map(|layer| {
                    let pose = effective_placement(&layer);
                    let pick_excluded = self
                        .resources
                        .placement()
                        .pick_excluded()
                        .with_untracked(|excluded| excluded.contains(&layer.instance_id));
                    SavedImageInstance {
                        instance_id: layer.instance_id,
                        dataset_id: layer.dataset_id,
                        source_revision: layer.source_revision,
                        visible: layer.visible,
                        translation_xyz: layer.transform.translation,
                        placement: Some(pose),
                        deformation: layer
                            .deformation
                            .as_ref()
                            .map(|deformation| deformation.field.clone()),
                        pick_excluded,
                    }
                })
                .collect(),
            analysis,
            fittings: crate::app::features::fitting::FittingState::get()
                .map(|state| state.capture())
                .unwrap_or_default(),
        }
    }

    pub(in crate::app) fn apply_viewer_snapshot(self, snapshot: ViewerSnapshot) {
        let finishes_shared_view = self
            .resources
            .presentation()
            .pending_shared_view()
            .is_some_and(|shared| shared.snapshot == snapshot);
        if !snapshot.image_instances.is_empty()
            && !self.viewer_snapshot_images_match(&snapshot.image_instances)
        {
            self.reconcile_viewer_snapshot_images(snapshot);
            return;
        }
        self.resources.placement().apply(
            crate::app::services::placement_store::PlacementCommand::OverlaySelectionsLoaded(
                snapshot
                    .instance_overlays
                    .iter()
                    .map(|o| {
                        (
                            o.instance_id.clone(),
                            SourceOverlaySelection {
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
            ),
        );
        self.resources.placement().apply(
            crate::app::services::placement_store::PlacementCommand::OverlayRevisionAdvanced,
        );
        self.resources.placement().apply(
            crate::app::services::placement_store::PlacementCommand::PickExclusionsLoaded(
                snapshot
                    .image_instances
                    .iter()
                    .filter(|instance| instance.pick_excluded)
                    .map(|instance| instance.instance_id.clone())
                    .collect(),
            ),
        );
        let available_channels = self
            .resources
            .workspace()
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
                self.resources
                    .workspace()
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
                .resources
                .workspace()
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
        self.resources.workspace().zoom_restored(PerPlane {
            xy: snapshot.workspace.zoom_2d[0],
            xz: snapshot.workspace.zoom_2d[1],
            yz: snapshot.workspace.zoom_2d[2],
        });
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::AnalysisSplitResized(
                snapshot.workspace.analysis_split_ratio.clamp(0.2, 0.8),
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::GridSplitResized(
                snapshot
                    .workspace
                    .grid_split_ratio
                    .map(|v| v.clamp(0.2, 0.8)),
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::CenteredZoomChanged(
                snapshot.workspace.centered_2d_zoom,
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::LinkedCursorChanged(
                snapshot.workspace.linked_cursor,
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::ImageVolumeVisibilityChanged(
                snapshot.workspace.image_volume_visible,
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::PaneSlotsRestored(
                snapshot.workspace.pane_slots.clone(),
            ),
        );
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::PlaneBookmarksChanged(
                snapshot.workspace.plane_bookmarks.clone(),
            ),
        );
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TimeSelectionPolicyChanged(
                snapshot.workspace.time_selection_policy,
            ),
        );
        let saved_windows = snapshot.slice_channel_windows.clone();
        let mut restored_windows = Vec::new();
        for layer in self.resources.workspace().layers.get_untracked().iter() {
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
        self.resources
            .workspace()
            .slice_windows_extended(restored_windows);
        apply_saved_pane(self, snapshot.workspace.pane_preset);
        if let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() {
            self.constrain_layout_to_shape(shape);
        }
        self.apply_scientific_scene(snapshot.scene, false);
        if let Some(state) = crate::app::features::fitting::FittingState::get() {
            state.restore(snapshot.fittings.clone());
        }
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
                    self.resources
                        .measurements()
                        .apply(crate::app::services::measurement_store::MeasurementCommand::Profile(
                            crate::app::services::measurement_store::ProfileTransition::NormalizeSet(normalize),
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
                    .resources
                    .measurements()
                    .object_layers()
                    .get_untracked()
                    .iter()
                    .any(|layer| layer.summary.name == object_table)
                {
                    let plot = match plot {
                        SavedGatePlot::Histogram => {
                            Some(crate::measurement_gate::GatePlotSpec::Histogram { x })
                        }
                        SavedGatePlot::Scatter => y.map(|y| {
                            crate::measurement_gate::GatePlotSpec::Scatter { x, y, color }
                        }),
                    };
                    if let Some(plot) = plot {
                        self.resources.measurements().apply(
                            crate::app::services::measurement_store::MeasurementCommand::Gate(
                                crate::app::services::measurement_store::GateTransition::Open(
                                    GateEditorState {
                                        object_name: object_table,
                                        plot,
                                        lut: MeasurementLut::default(),
                                        gate: decode_gate(gate),
                                        response: None,
                                        loading: true,
                                        error: None,
                                    },
                                ),
                            ),
                        );
                        self.gates.request_plot();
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
        if self
            .resources
            .workspace()
            .voxel_shape
            .get_untracked()
            .is_some()
        {
            let restored_identity = self.workspace_requests.identity();
            let runtime = self.resources.runtime();
            request_animation_frame(move || {
                if restored_identity
                    .as_ref()
                    .is_some_and(|identity| self.workspace_requests.accepts(identity))
                {
                    self.shell.layout_changed();
                    runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::LayoutReadinessChanged(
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
        self.shell.status(format!(
            "Applied shared view ({applied_channels} channel settings){suffix}"
        ));
        if finishes_shared_view {
            // Keep staging authoritative through peer restoration and every layout write.
            self.resources.presentation().apply(
                crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(
                    None,
                ),
            );
            self.request_volume(); // A completed 3D snapshot may now render; a 2D one stays idle.
        }
    }

    pub(in crate::app) fn viewer_snapshot_images_match(
        self,
        wanted: &[SavedImageInstance],
    ) -> bool {
        let current = self.resources.workspace().layers.get_untracked();
        current.len() == wanted.len()
            && current.iter().zip(wanted).all(|(current, wanted)| {
                current.instance_id == wanted.instance_id
                    && current.dataset_id == wanted.dataset_id
                    && current.source_revision == wanted.source_revision
                    && current.visible == wanted.visible
                    && wanted
                        .placement_for_source_origin(current.source_transform.translation)
                        .is_ok_and(|pose| effective_placement(current) == pose)
                    && wanted.deformation.as_ref().is_none_or(|field| {
                        current
                            .deformation
                            .as_ref()
                            .is_some_and(|deformation| &deformation.field == field)
                    })
            })
    }

    /// Reconstruct image peers before applying channel/camera state. This intentionally uses the
    /// same public layer endpoints as direct UI actions, keeping one mutation path and ensuring
    /// the server renderer and every 2D tile route see the same ordered scene.
    pub(in crate::app) fn reconcile_viewer_snapshot_images(self, snapshot: ViewerSnapshot) {
        let commands = self.resources.workspace().commands();
        self.shell
            .status("Validating comparison sources and restoring placement…");
        self.movie_requests.restore_comparison(
            snapshot.clone(),
            UnsyncCallback::new(move |result: Result<(Vec<newvolim_protocol::LayerChannelSummary>, ViewerSnapshot), String>| {
                let commands = commands.clone();
                let snapshot = snapshot.clone();
                match result {
                    Ok((layers, restored)) => {
                        // Instances restored onto newer source revisions (see restore_comparison);
                        // the restored snapshot carries them, so applying it does not restore again.
                        let republished: Vec<String> = snapshot
                            .image_instances
                            .iter()
                            .filter(|wanted| {
                                layers.iter().any(|layer| {
                                    layer.instance_id == wanted.instance_id
                                        && layer.source_revision != wanted.source_revision
                                })
                            })
                            .map(|wanted| wanted.instance_id.clone())
                            .collect();
                        // A pending shared view continues with the rebased snapshot (it is
                        // finished by identity with the snapshot that is applied).
                        if let Some(mut shared) = self.resources.presentation().pending_shared_view() {
                            if shared.snapshot == snapshot && restored != snapshot {
                                shared.snapshot = restored.clone();
                                self.resources.presentation().apply(
                                    crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(Some(shared)),
                                );
                            }
                        }
                        commands.dispatch(DatasetCommand::ImageLayersLoaded(layers));
                        self.refresh_peer_annotations();
                        self.apply_viewer_snapshot(restored);
                        if !republished.is_empty() {
                            self.shell.status(format!(
                                "Applied shared view; images republished since it was saved ({}) are shown with their current data",
                                republished.join(", ")
                            ));
                        }
                    }
                    Err(e) => {
                        self.resources.presentation().apply(
                            crate::app::services::presentation_store::PresentationCommand::SharedViewStaged(None),
                        );
                        self.fail(e);
                    }
                }
            }),
        );
    }

    pub(in crate::app) fn try_apply_pending_shared_view(self) {
        if self.movie_requests.comparison_pending() {
            return;
        }
        if self
            .resources
            .measurements()
            .feature_loading()
            .get_untracked()
            || self.resources.workspace().layers.get_untracked().is_empty()
        {
            return;
        }
        let Some(shared) = self.resources.presentation().pending_shared_view() else {
            return;
        };
        // Routes may be a presentation alias, a bare canonical ID, or a source-qualified
        // token. Shared-view ownership belongs to the canonical catalog key, not that string.
        let shared_key = self
            .identity
            .catalog()
            .with_untracked(|catalog| catalog.key_for_route(&shared.dataset_id));
        if shared_key.is_none() || shared_key != self.identity.dataset_key().get_untracked() {
            return;
        }
        self.resources.presentation().apply(
            crate::app::services::presentation_store::PresentationCommand::DefaultViewPending(
                false,
            ),
        );
        self.apply_viewer_snapshot(shared.snapshot);
    }
}
