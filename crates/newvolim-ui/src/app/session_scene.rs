// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn refresh_annotation_snapshots(self, dataset: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<Vec<AnnotationSnapshotSummary>>(&annotation_snapshots_url(
                &origin, &dataset,
            ))
            .await
            {
                Ok(snapshots) => self.segmentation.snapshots.set(snapshots),
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn current_scientific_scene(self) -> SceneSnapshot {
        let image_layers = self.workspace.layers.get_untracked();
        let channel_windows = self.workspace.slice_windows.get_untracked();
        let volume_exclusions = self.workspace.volume_channel_exclusions.get_untracked();
        let volume_isosurfaces = self.workspace.volume_channel_isosurfaces.get_untracked();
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
            self.features
                .label_layers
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
            self.measurements
                .object_layers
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
        layers.extend(self.annotations.layers.get_untracked().iter().map(|layer| {
            MovieLayerState {
                stable_key: format!(
                    "annotation:{}:{}",
                    self.annotations.instance.get_untracked(),
                    layer.id
                ),
                kind: MovieLayerKind::Annotation,
                source_dataset: None,
                source_revision: None,
                visible: layer.visible,
                opacity: self.annotations.opacity.get_untracked() as f32,
                style_revision: None,
                filter_revision: None,
            }
        }));
        for (key, visible) in self.annotations.visibility.get_untracked() {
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
        let camera = self.camera.get_untracked();
        let label_styles = self
            .features
            .label_layers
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
                selected_3d_mode: if !layer.highlight_selected_3d {
                    MovieSelectedLabel3dMode::None
                } else if !layer.selected_surface_only {
                    MovieSelectedLabel3dMode::Filled
                } else if layer.selected_surface_excludes_volume_boundary {
                    MovieSelectedLabel3dMode::SurfaceInner
                } else {
                    MovieSelectedLabel3dMode::SurfaceEdge
                },
                all_3d_mode: if !layer.show_all_3d {
                    MovieSelectedLabel3dMode::None
                } else if !layer.all_3d_surface_only {
                    MovieSelectedLabel3dMode::Filled
                } else if layer.all_3d_excludes_volume_boundary {
                    MovieSelectedLabel3dMode::SurfaceInner
                } else {
                    MovieSelectedLabel3dMode::SurfaceEdge
                },
                selected_3d_color: layer.selected_3d_color,
                shade_selected_3d: layer.shade_selected_3d,
                shade_all_3d: layer.shade_all_3d,
            })
            .collect();
        SceneSnapshot {
            camera: MovieCamera {
                orientation: camera.orientation,
                focus_xyz: self.workspace.focus.get_untracked(),
                zoom: camera.zoom,
                projection: MovieProjection::Orthographic,
            },
            timepoint: self.workspace.timepoint.get_untracked(),
            channels,
            layers,
            label_styles,
            object_overlays: self.object_overlay_requests(),
            slices_xyz: self.workspace.focus.get_untracked(),
            depth_scale: self.depth_scale.get_untracked(),
            overlays: MovieOverlayState {
                scale_bar: false,
                scale_unit: self
                    .workspace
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

    pub(super) fn apply_movie_scene(self, scene: SceneSnapshot) {
        self.apply_scientific_scene(scene, true);
    }

    pub(super) fn apply_scientific_scene(self, scene: SceneSnapshot, movie_preview: bool) {
        if movie_preview && self.renderer.get_untracked() == Renderer::Browser {
            self.renderer.set(Renderer::Server);
            self.notice.set(Some(
                "Movie preview uses the deterministic server renderer".into(),
            ));
        }
        if movie_preview {
            self.presentation.movie_frame_scene.set(Some(scene.clone()));
        }
        self.camera.set(Camera {
            orientation: scene.camera.orientation,
            zoom: scene.camera.zoom,
            roll_degrees: 0.0,
        });
        self.workspace.focus.set(scene.camera.focus_xyz);
        // Explicit saved focus must survive the first image-shape response.
        self.navigation_seeded.set_value(true);
        self.workspace.crosshair.set(
            scene
                .camera
                .focus_xyz
                .map(|value| value.max(0.0).floor() as u32),
        );
        self.depth_scale.set(scene.depth_scale);
        self.workspace.timepoint.set(
            scene.timepoint.min(
                self.workspace
                    .timepoint_count
                    .get_untracked()
                    .saturating_sub(1),
            ),
        );
        self.workspace.layers.update(|layers| {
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
        });
        let mut exclusions = HashSet::new();
        let mut isosurfaces = HashMap::new();
        let mut applied_windows = Vec::new();
        for layer in self.workspace.layers.get_untracked().iter() {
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
        self.workspace.slice_windows.update(|windows| {
            for (key, window) in applied_windows {
                windows.insert(key, window);
            }
        });
        self.workspace.volume_channel_exclusions.set(exclusions);
        self.workspace.volume_channel_isosurfaces.set(isosurfaces);
        self.features.label_layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("label:{}", layer.summary.name))
                {
                    layer.visible = state.visible;
                    layer.opacity = f64::from(state.opacity);
                }
                if let Some(style) = scene
                    .label_styles
                    .iter()
                    .find(|style| style.stable_key == format!("label:{}", layer.summary.name))
                {
                    layer.color_domain = style
                        .color_domain
                        .as_deref()
                        .and_then(|value| ngff_label_map::DomainId::new(value.to_owned()).ok());
                    layer.outline = style.outline;
                    layer.hover_outline = style.hover_outline;
                    layer.show_fragments = style.show_fragments;
                    layer.isolate = style.isolate;
                    layer.toggled_only = style.toggled_only;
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
                    layer.selected = selected.pop();
                    layer.additional_selected = selected;
                    layer.highlight_selected_3d =
                        style.selected_3d_mode != MovieSelectedLabel3dMode::None;
                    layer.selected_surface_only = matches!(
                        style.selected_3d_mode,
                        MovieSelectedLabel3dMode::SurfaceEdge
                            | MovieSelectedLabel3dMode::SurfaceInner
                    );
                    layer.selected_surface_excludes_volume_boundary =
                        style.selected_3d_mode == MovieSelectedLabel3dMode::SurfaceInner;
                    layer.show_all_3d = style.all_3d_mode != MovieSelectedLabel3dMode::None;
                    layer.all_3d_surface_only = matches!(
                        style.all_3d_mode,
                        MovieSelectedLabel3dMode::SurfaceEdge
                            | MovieSelectedLabel3dMode::SurfaceInner
                    );
                    layer.all_3d_excludes_volume_boundary =
                        style.all_3d_mode == MovieSelectedLabel3dMode::SurfaceInner;
                    layer.selected_3d_color = style.selected_3d_color;
                    layer.shade_selected_3d = style.shade_selected_3d;
                    layer.shade_all_3d = style.shade_all_3d;
                }
            }
        });
        self.measurements.object_layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("object:{}", layer.summary.name))
                {
                    layer.visible = state.visible;
                    layer.opacity = f64::from(state.opacity);
                }
                if let Some(overlay) = scene
                    .object_overlays
                    .iter()
                    .find(|overlay| overlay.name == layer.summary.name)
                {
                    layer.color = overlay.color;
                    layer.opacity = f64::from(overlay.opacity);
                    layer.size_by = overlay.size_by;
                    layer.color_by = overlay.color_by;
                    layer.categorical = overlay.categorical;
                    layer.display_mode = if overlay.toggled_only {
                        ObjectDisplayMode::Toggled
                    } else {
                        ObjectDisplayMode::All
                    };
                    if let Some(radius) = overlay.radius_pixels {
                        layer.size =
                            f64::from(radius) * 2.0 / window().device_pixel_ratio().max(0.5);
                    }
                    layer.filters.fill(None);
                    if let Some(gate) = overlay
                        .gate
                        .as_deref()
                        .and_then(|value| serde_json::from_str::<GateDefinition>(value).ok())
                    {
                        for clause in gate.all {
                            if let GateClause::Range { range } = clause {
                                if let Some(index) = layer
                                    .summary
                                    .columns
                                    .iter()
                                    .position(|column| column.name == range.column)
                                {
                                    layer.filters[index] = Some([range.min, range.max]);
                                }
                            }
                        }
                    }
                }
            }
        });
        self.annotations.visibility.set(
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
        self.annotations.layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene.layers.iter().find(|state| {
                    state.stable_key
                        == format!(
                            "annotation:{}:{}",
                            self.annotations.instance.get_untracked(),
                            layer.id
                        )
                        || (self.annotations.instance.get_untracked() == "primary"
                            && state.stable_key == format!("annotation:{}", layer.id))
                }) {
                    layer.visible = state.visible;
                }
            }
        });
        self.measurements
            .feature_generation
            .update(|value| *value = value.wrapping_add(1));
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
        if movie_preview {
            self.request_orthogonal();
            self.request_volume();
        } else {
            self.sync_image_display_state();
        }
    }

    pub(super) fn frame_movie_scene(self) -> Option<SceneSnapshot> {
        self.presentation.movie.get_untracked()?;
        if self.presentation.movie_playing.get_untracked() {
            return self.presentation.movie_frame_scene.get_untracked();
        }
        let mut current = self.current_scientific_scene();
        if let Some(evaluated) = self.presentation.movie_frame_scene.get_untracked() {
            current.overlays = evaluated.overlays;
        }
        Some(current)
    }

    /// A volume-only display override. Hiding intensity must not mutate image layer visibility,
    /// because those same layers still feed the linked 2D panes.
    pub(super) fn frame_volume_scene(self) -> Option<SceneSnapshot> {
        let visible = self.image_volume_visible.get_untracked();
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

    pub(super) fn refresh_movies(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match get_json::<Vec<MovieProjectSummary>>(&movies_url(&origin, &dataset)).await {
                Ok(movies) if self.dataset.get_untracked().as_ref() == Some(&dataset) => {
                    self.presentation.movies.set(movies)
                }
                Ok(_) => {}
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn current_viewer_snapshot(self) -> ViewerSnapshot {
        let analysis = if let Some(profile) = self.measurements.line_profile.get_untracked() {
            Some(AnalysisView::LineProfile {
                plane: profile.plane,
                line: profile.line,
                level: profile.level,
                normalize: self.measurements.profile_normalize.get_untracked(),
            })
        } else {
            self.measurements
                .gate_editor
                .get_untracked()
                .map(|editor| AnalysisView::Gate {
                    object_table: editor.object_name,
                    plot: match editor.kind {
                        GatePlotKind::Histogram => SavedGatePlot::Histogram,
                        GatePlotKind::Scatter => SavedGatePlot::Scatter,
                    },
                    x: editor.x,
                    y: editor.y,
                    color: editor.color,
                    gate: save_gate(&editor.gate),
                })
        };
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            instance_overlays: self.instance_overlay_requests(),
            scene: self.current_scientific_scene(),
            workspace: WorkspaceView {
                pane_preset: save_pane_preset(
                    self.pane_preset.get_untracked(),
                    self.view_mode.get_untracked(),
                ),
                zoom_2d: {
                    let zoom = self.workspace.zoom_2d.get_untracked();
                    [zoom.xy, zoom.xz, zoom.yz]
                },
                analysis_split_ratio: self.analysis_split_ratio.get_untracked(),
                grid_split_ratio: self.grid_split_ratio.get_untracked(),
                centered_2d_zoom: self.centered_2d_zoom.get_untracked(),
                image_volume_visible: self.image_volume_visible.get_untracked(),
            },
            slice_channel_windows: {
                let windows = self.workspace.slice_windows.get_untracked();
                self.workspace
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
                .workspace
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

    pub(super) fn apply_viewer_snapshot(self, snapshot: ViewerSnapshot) {
        if !snapshot.image_instances.is_empty()
            && !self.viewer_snapshot_images_match(&snapshot.image_instances)
        {
            self.reconcile_viewer_snapshot_images(snapshot);
            return;
        }
        self.placement.overlay_states.set(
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
        );
        let available_channels = self
            .workspace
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
                self.workspace.layers.get_untracked().iter().any(|layer| {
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
                .workspace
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
        self.workspace.zoom_2d.set(PerPlane {
            xy: snapshot.workspace.zoom_2d[0],
            xz: snapshot.workspace.zoom_2d[1],
            yz: snapshot.workspace.zoom_2d[2],
        });
        self.analysis_split_ratio
            .set(snapshot.workspace.analysis_split_ratio.clamp(0.2, 0.8));
        self.grid_split_ratio.set(
            snapshot
                .workspace
                .grid_split_ratio
                .map(|v| v.clamp(0.2, 0.8)),
        );
        self.centered_2d_zoom
            .set(snapshot.workspace.centered_2d_zoom);
        self.image_volume_visible
            .set(snapshot.workspace.image_volume_visible);
        let saved_windows = snapshot.slice_channel_windows.clone();
        self.workspace.slice_windows.update(|windows| {
            for layer in self.workspace.layers.get_untracked().iter() {
                for channel in &layer.channels {
                    if let Some(saved) = saved_windows.iter().find(|saved| {
                        saved.dataset_id == layer.dataset_id
                            && saved.layer_key == format!("image:{}", layer.instance_id)
                            && match (&saved.channel_name, &channel.label) {
                                (Some(left), Some(right)) => left == right,
                                _ => saved.source_index_fallback == channel.source_index,
                            }
                    }) {
                        windows.insert((layer.layer_id, channel.source_index), saved.window);
                    }
                }
            }
        });
        apply_saved_pane(self, snapshot.workspace.pane_preset);
        if let Some(shape) = self.workspace.voxel_shape.get_untracked() {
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
                self.measurements.profile_normalize.set(normalize);
                self.request_line_profile(plane, line, level);
            }
            Some(AnalysisView::Gate {
                object_table,
                plot,
                x,
                y,
                color,
                gate,
            }) => {
                if self
                    .measurements
                    .object_layers
                    .get_untracked()
                    .iter()
                    .any(|layer| layer.summary.name == object_table)
                {
                    self.measurements.gate_editor.set(Some(GateEditorState {
                        object_name: object_table,
                        kind: match plot {
                            SavedGatePlot::Histogram => GatePlotKind::Histogram,
                            SavedGatePlot::Scatter => GatePlotKind::Scatter,
                        },
                        x,
                        y,
                        color,
                        lut: MeasurementLut::default(),
                        gate: load_gate(gate),
                        response: None,
                        loading: true,
                        error: None,
                    }));
                    self.request_gate_plot();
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
        if self.workspace.voxel_shape.get_untracked().is_some() {
            let restored_dataset = self.dataset.get_untracked();
            request_animation_frame(move || {
                if self.dataset.get_untracked() == restored_dataset {
                    self.layout_tick.update(|tick| *tick += 1);
                    self.dataset_layout_ready.set(true);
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

    pub(super) fn viewer_snapshot_images_match(self, wanted: &[SavedImageInstance]) -> bool {
        let current = self.workspace.layers.get_untracked();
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
    pub(super) fn reconcile_viewer_snapshot_images(self, snapshot: ViewerSnapshot) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = format!(
            "{}/restore",
            layers_url(&self.origin.get_untracked(), &dataset)
        );
        self.status
            .set("Validating comparison sources and restoring placement…".into());
        spawn_local(async move {
            match post_json::<Vec<LayerChannelSummary>, _>(&url, &snapshot).await {
                Ok(layers) if self.dataset.get_untracked().as_ref() == Some(&dataset) => {
                    self.workspace.layers.set(layers);
                    self.refresh_peer_annotations();
                    self.apply_viewer_snapshot(snapshot);
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
        });
    }

    pub(super) fn try_apply_pending_shared_view(self) {
        if self.measurements.feature_loading.get_untracked()
            || self.workspace.layers.get_untracked().is_empty()
        {
            return;
        }
        let Some(shared) = self.presentation.pending_shared_view.get_value() else {
            return;
        };
        if self.dataset.get_untracked().as_deref() != Some(shared.dataset_id.as_str()) {
            return;
        }
        self.presentation.pending_shared_view.set_value(None);
        self.presentation.pending_default_view.set_value(false);
        // Explicit shared navigation takes priority over cached tab history.
        self.tab_workspaces
            .update_value(TabWorkspaceStore::cancel_restore);
        self.apply_viewer_snapshot(shared.snapshot);
    }

    pub(super) fn tab_restore_token(self, dataset: &str) -> Option<WorkspaceToken> {
        self.tab_workspaces
            .try_update_value(|tabs| tabs.token_for(dataset))
            .flatten()
    }

    pub(super) fn workspace_request_identity(self) -> Option<WorkspaceRequestIdentity> {
        let route_name = self.dataset.get_untracked()?;
        Some(WorkspaceRequestIdentity {
            origin: self.origin.get_untracked(),
            token: self.tab_restore_token(&route_name)?,
            route_name,
            workspace: self.workspace.identity.get_untracked()?,
        })
    }

    pub(super) fn accepts_workspace_request(self, identity: &WorkspaceRequestIdentity) -> bool {
        self.origin.get_untracked() == identity.origin
            && self.dataset.get_untracked().as_deref() == Some(identity.route_name.as_str())
            && self.tab_restore_token(&identity.route_name) == Some(identity.token)
            && self.workspace.identity.get_untracked().as_ref() == Some(&identity.workspace)
    }

    pub(super) fn accepts_workspace_metadata(&self, identity: &WorkspaceRequestIdentity) -> bool {
        let Some(active) = self.workspace.identity.get_untracked() else {
            return false;
        };
        self.origin.get_untracked() == identity.origin
            && self.dataset.get_untracked().as_deref() == Some(identity.route_name.as_str())
            && self.tab_restore_token(&identity.route_name) == Some(identity.token)
            && active.token == identity.workspace.token
            && active.dataset_id == identity.workspace.dataset_id
            && active.publication == identity.workspace.publication
    }

    pub(super) fn finish_tab_metadata(
        self,
        dataset: &str,
        token: Option<WorkspaceToken>,
        part: MetadataPart,
    ) {
        let Some(token) = token else {
            return;
        };
        let mut ready = None;
        self.tab_workspaces.update_value(|tabs| {
            if tabs.metadata_ready(token, dataset, part) {
                ready = tabs.take_metadata_ready();
            }
        });
        let Some((token, wanted, snapshot)) = ready else {
            return;
        };
        if self.dataset.get_untracked().as_deref() != Some(wanted.as_str()) {
            return;
        }
        self.apply_viewer_snapshot(snapshot);
        self.tab_workspaces
            .update_value(|tabs| _ = tabs.restored(token, &wanted));
        self.status
            .set(format!("Restored cached view for {wanted}"));
    }

    pub(super) fn fail_tab_metadata(
        self,
        dataset: &str,
        token: Option<WorkspaceToken>,
        part: MetadataPart,
    ) {
        let Some(token) = token else {
            return;
        };
        let mut ready = None;
        self.tab_workspaces.update_value(|tabs| {
            if tabs.metadata_failed(token, dataset, part) {
                ready = tabs.take_metadata_ready();
            }
        });
        let Some((token, wanted, snapshot)) = ready else {
            return;
        };
        if self.dataset.get_untracked().as_deref() != Some(wanted.as_str()) {
            return;
        }
        self.apply_viewer_snapshot(snapshot);
        self.tab_workspaces
            .update_value(|tabs| _ = tabs.restored(token, &wanted));
    }
}
