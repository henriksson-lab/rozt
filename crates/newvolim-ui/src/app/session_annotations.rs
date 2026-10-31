// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn refresh_annotations(self) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        self.refresh_peer_annotations();
        let url = annotation_layers_url(&self.origin.get_untracked(), &dataset);
        let annotation_dataset = dataset.clone();
        self.annotations.loading.set(true);
        self.annotations.loading_count.set(None);
        self.update_busy();
        spawn_local(async move {
            match get_json::<Vec<AnnotationLayer>>(&url).await {
                Ok(mut layers) => {
                    if self.annotation_dataset_id().as_ref() != Some(&annotation_dataset) {
                        return;
                    }
                    // A tab switch retains unsaved annotation layers in memory. Fresh server
                    // metadata may update clean layers, but must never replace a dirty local
                    // layer merely because its tab was inactive while this request ran.
                    let mut dirty = self
                        .annotations
                        .layers
                        .get_untracked()
                        .into_iter()
                        .filter(|layer| layer.dirty)
                        .map(|layer| (layer.id, layer))
                        .collect::<HashMap<_, _>>();
                    for layer in &mut layers {
                        if let Some(local) = dirty.remove(&layer.id) {
                            if !layer.dirty {
                                *layer = local;
                            }
                        }
                    }
                    layers.extend(dirty.into_values());
                    for layer in &mut layers {
                        layer.visible = self.annotation_visible_for(
                            &self.annotations.instance.get_untracked(),
                            layer.id,
                            layer.visible,
                        );
                    }

                    let annotation_count = layers.iter().map(|layer| layer.annotations.len()).sum();
                    let has_annotations = layers
                        .iter()
                        .any(|layer| layer.visible && !layer.annotations.is_empty());
                    let active = self.annotations.layer.get_untracked();
                    if let Some(id) = active {
                        let current = self.current_annotation_style();
                        self.annotations.styles.update_value(|styles| {
                            styles.insert(id, current);
                        });
                    }
                    let color_keys = layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let defaults = assign_distinct_colors(
                        color_keys.iter().map(String::as_str),
                        self.reserved_overlay_colors(),
                    );
                    self.annotations.styles.update_value(|styles| {
                        for (layer, key) in layers.iter().zip(&color_keys) {
                            styles
                                .entry(layer.id)
                                .or_insert_with(|| AnnotationViewStyle {
                                    class_color: defaults[key],
                                    ..AnnotationViewStyle::default()
                                });
                        }
                    });
                    self.select_annotation_layer(
                        active
                            .filter(|id| {
                                layers.iter().any(|layer| {
                                    layer.id == *id
                                        && (layer.kind == AnnotationLayerKind::Landmark)
                                            == (self.annotations.editor_active.get_untracked() == 0)
                                })
                            })
                            .or_else(|| {
                                layers
                                    .iter()
                                    .find(|layer| {
                                        (layer.kind == AnnotationLayerKind::Landmark)
                                            == (self.annotations.editor_active.get_untracked() == 0)
                                    })
                                    .map(|layer| layer.id)
                            }),
                    );
                    self.annotations.layers.set(layers);
                    self.annotations.loading_count.set(Some(annotation_count));
                    if has_annotations
                        && self
                            .workspace
                            .voxel_shape
                            .get_untracked()
                            .is_some_and(|shape| shape[2] > 1)
                    {
                        self.request_volume();
                    }
                    request_animation_frame(move || {
                        request_animation_frame(move || {
                            if self.annotation_dataset_id().as_ref() == Some(&annotation_dataset) {
                                self.annotations.loading.set(false);
                                self.annotations.loading_count.set(None);
                                self.update_busy();
                            }
                        })
                    });
                }
                Err(message) => {
                    if self.annotation_dataset_id().as_ref() == Some(&annotation_dataset) {
                        self.annotations.loading.set(false);
                        self.annotations.loading_count.set(None);
                        self.update_busy();
                        self.fail(message);
                    }
                }
            }
        });
        let tables_url = annotation_roi_tables_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            if let Ok(tables) = get_json::<Vec<RoiTableSummary>>(&tables_url).await {
                self.annotations.roi_tables.set(tables);
            }
        });
    }

    pub(super) fn set_annotation_layer_for(self, dataset: &str, mut updated: AnnotationLayer) {
        self.annotations.peers.update(|sources| {
            if let Some(source) = sources.iter_mut().find(|s| s.dataset_id == dataset) {
                if let Some(layer) = source.layers.iter_mut().find(|l| l.id == updated.id) {
                    *layer = updated.clone();
                } else {
                    source.layers.push(updated.clone());
                }
            }
        });
        if self.annotation_dataset_id().as_deref() != Some(dataset) {
            return;
        }
        updated.visible = self.annotation_visible_for(
            &self.annotations.instance.get_untracked(),
            updated.id,
            updated.visible,
        );
        self.annotations.layers.update(|layers| {
            if let Some(existing) = layers.iter_mut().find(|l| l.id == updated.id) {
                *existing = updated;
            } else {
                layers.push(updated);
            }
        });
    }

    /// Colours already carrying meaning in the current dataset. New analysis overlays are
    /// allocated around these rather than starting from a fixed yellow or cyan.
    pub(super) fn reserved_overlay_colors(self) -> Vec<[u8; 3]> {
        let mut colors = self
            .workspace
            .layers
            .get_untracked()
            .into_iter()
            .flat_map(|layer| layer.channels)
            .map(|channel| channel.color_srgb)
            .collect::<Vec<_>>();
        colors.extend(
            self.measurements
                .object_layers
                .get_untracked()
                .into_iter()
                .map(|layer| layer.color),
        );
        colors.extend(
            self.annotations
                .styles
                .get_value()
                .values()
                .map(|style| style.class_color),
        );
        colors
    }

    pub(super) fn active_annotations(self) -> Vec<Annotation> {
        let id = self.annotations.layer.get_untracked();
        self.annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == id)
            .map(|layer| layer.annotations)
            .unwrap_or_default()
    }

    pub(super) fn current_annotation_style(self) -> AnnotationViewStyle {
        AnnotationViewStyle {
            class: self.annotations.class.get(),
            class_color: self.annotations.class_color.get(),
            object_type: self.annotations.object_type.get(),
            stroke_width: self.annotations.stroke_width.get(),
            dense_region: self.annotations.dense_region.get(),
            filter: self.annotations.filter.get(),
            world_radius: self.annotations.world_radius.get(),
            radius: self.annotations.radius.get(),
            class_radii: self.annotations.class_radii.get(),
            filled: self.annotations.filled.get(),
            color_by_class: self.annotations.color_by_class.get(),
            opacity: self.annotations.opacity.get(),
            point_size: self.annotations.point_size.get(),
            slab: self.annotations.slab.get(),
        }
    }

    pub(super) fn select_annotation_layer(self, next: Option<u64>) {
        let previous = self.annotations.layer.get_untracked();
        if previous == next {
            return;
        }
        if let Some(id) = previous {
            let style = self.current_annotation_style();
            self.annotations.styles.update_value(|styles| {
                styles.insert(id, style);
            });
        }
        let style = next
            .and_then(|id| self.annotations.styles.get_value().get(&id).cloned())
            .unwrap_or_default();
        self.annotations.class.set(style.class);
        self.annotations.class_color.set(style.class_color);
        self.annotations.object_type.set(style.object_type);
        self.annotations.stroke_width.set(style.stroke_width);
        self.annotations.dense_region.set(style.dense_region);
        self.annotations.filter.set(style.filter);
        self.annotations.world_radius.set(style.world_radius);
        self.annotations.radius.set(style.radius);
        self.annotations.class_radii.set(style.class_radii);
        self.annotations.filled.set(style.filled);
        self.annotations.color_by_class.set(style.color_by_class);
        self.annotations.opacity.set(style.opacity);
        self.annotations.point_size.set(style.point_size);
        self.annotations.slab.set(style.slab);
        self.annotations.layer.set(next);
        self.annotations.selected.set(None);
    }

    pub(super) fn edit_selected_annotation(self, edit: impl FnOnce(&mut Annotation)) {
        let Some(id) = self.annotations.selected.get_untracked() else {
            return;
        };
        let Some(mut annotation) = self
            .active_annotations()
            .into_iter()
            .find(|item| item.id == id)
        else {
            return;
        };
        edit(&mut annotation);
        self.remember_annotations();
        self.update_annotation(annotation);
    }

    pub(super) fn remember_annotations(self) {
        let Some(layer) = self.annotations.layer.get_untracked() else {
            return;
        };
        let rows = self.active_annotations();
        self.annotations.undo.update_value(|history| {
            history.push((layer, rows));
            if history.len() > 50 {
                history.remove(0);
            }
        });
    }

    pub(super) fn undo_annotations(self) {
        let Some((layer, rows)) = self.annotations.undo.get_value().last().cloned() else {
            return;
        };
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let url = format!(
            "{}/state",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match put_json::<AnnotationLayer, _>(&url, &rows).await {
                Ok(updated) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations.undo.update_value(|history| {
                        history.pop();
                    });
                    self.select_annotation_layer(Some(layer));
                    self.set_annotation_layer_for(&dataset, updated);
                    self.annotations.selected.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn finish_annotation_draft(self) {
        if self
            .annotation_image()
            .is_some_and(|i| i.layer_id != 0 || !effective_placement(&i).is_identity())
        {
            self.annotations.draft.set(Vec::new());
            self.fail("Use source-owned 3D landmarks to annotate a placed image; planar ROI drawing needs its native view");
            return;
        }
        let points = self.annotations.draft.get_untracked();
        self.annotations.draft.set(Vec::new());
        let tool = self.annotations.tool.get_untracked();
        let Some((geometry, is_ellipse)) = annotation_geometry(tool, &points) else {
            return;
        };
        let plane = self.annotations.draft_plane.get_untracked();
        let cut = self.workspace.crosshair.get_untracked()[plane.axes().2] as i32;
        self.add_annotation(Annotation {
            geometry,
            is_ellipse,
            plane: AnnotationPlane::at(cut, self.workspace.timepoint.get_untracked() as i32),
            orthogonal_plane: plane,
            ..Annotation::default()
        });
    }

    pub(super) fn request_line_profile(self, plane: Plane, line: [[f64; 2]; 2], level: u32) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.workspace.layers.get_untracked().into_iter().next(),
        ) else {
            return;
        };
        if self
            .workspace
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] == 1)
            && self.pane_preset.get_untracked() != PanePreset::TwoDProfile
        {
            self.previous_preset
                .set_value(Some(self.pane_preset.get_untracked()));
            self.set_pane_preset(PanePreset::TwoDProfile);
        }
        let channels = layer
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .map(|channel| channel.source_index)
            .collect::<Vec<_>>();
        if channels.is_empty() {
            self.measurements.line_profile.set(Some(LineProfileView {
                plane,
                line,
                level,
                response: None,
                loading: false,
                error: Some("No enabled image channels to sample".into()),
            }));
            return;
        }
        let generation = self
            .measurements
            .profile_generation
            .get_value()
            .wrapping_add(1);
        self.measurements.profile_generation.set_value(generation);
        self.measurements.line_profile.set(Some(LineProfileView {
            plane,
            line,
            level,
            response: None,
            loading: true,
            error: None,
        }));
        let url = plane_profile_url(
            &self.origin.get_untracked(),
            &dataset,
            plane,
            level,
            line[0],
            line[1],
            self.workspace.focus.get_untracked()[plane.axes().2],
            &channels,
        );
        spawn_local(async move {
            let result = get_json::<LineProfileResponse>(&url).await;
            if self.measurements.profile_generation.get_value() != generation {
                return;
            }
            self.measurements.line_profile.update(|profile| {
                let Some(profile) = profile else { return };
                profile.loading = false;
                match result {
                    Ok(response) => profile.response = Some(response),
                    Err(message) => profile.error = Some(message),
                }
            });
        });
    }

    pub(super) fn close_line_profile(self) {
        self.measurements.line_profile.set(None);
        self.annotations.draft.set(Vec::new());
        if self.pane_preset.get_untracked() == PanePreset::TwoDProfile {
            self.set_pane_preset(
                self.previous_preset
                    .get_value()
                    .unwrap_or(PanePreset::TwoDReview),
            );
            self.previous_preset.set_value(None);
        }
    }

    pub(super) fn refresh_line_profile(self) {
        if let Some(profile) = self.measurements.line_profile.get_untracked() {
            self.request_line_profile(profile.plane, profile.line, profile.level);
        }
    }

    pub(super) fn create_annotation_layer(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let url = annotation_layers_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            let body = AnnotationLayerCreateRequest {
                name,
                kind: AnnotationLayerKind::Annotation,
                coordinate_system: None,
            };
            match post_json::<AnnotationLayer, _>(&url, &body).await {
                Ok(layer) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    self.annotations.styles.update_value(|styles| {
                        styles.insert(
                            layer.id,
                            AnnotationViewStyle {
                                class_color: color,
                                ..AnnotationViewStyle::default()
                            },
                        );
                    });
                    self.select_annotation_layer(Some(layer.id));
                    self.set_annotation_layer_for(&dataset, layer);
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn create_landmark_layer(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let dimensions = if self
            .workspace
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] > 1)
        {
            3
        } else {
            2
        };
        let axes = if dimensions == 3 {
            vec![Axis3::X, Axis3::Y, Axis3::Z]
        } else {
            vec![Axis3::X, Axis3::Y]
        };
        let coordinate_system = LandmarkCoordinateSystem {
            id: format!("dataset:{dataset}:level-zero-voxel-centres"),
            dataset_id: dataset.clone(),
            source_revision: self
                .annotation_image()
                .map(|i| i.source_revision)
                .unwrap_or_default(),
            axes,
            // The numbers are intrinsic voxel-centre indices, not physical lengths.  Physical
            // axis units remain available from the dataset transform and are applied when the
            // landmark is projected into the render scene.
            units: vec![None; dimensions],
            space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
        };
        let url = annotation_layers_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            let body = AnnotationLayerCreateRequest {
                name,
                kind: AnnotationLayerKind::Landmark,
                coordinate_system: Some(coordinate_system),
            };
            match post_json::<AnnotationLayer, _>(&url, &body).await {
                Ok(layer) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    self.annotations.styles.update_value(|styles| {
                        styles.insert(
                            layer.id,
                            AnnotationViewStyle {
                                class_color: color,
                                point_size: 13.0,
                                slab: 8.0,
                                ..AnnotationViewStyle::default()
                            },
                        );
                    });
                    self.select_annotation_layer(Some(layer.id));
                    self.set_annotation_layer_for(&dataset, layer);
                    self.annotations.tool.set(AnnotationTool::LandmarkPlace);
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn add_landmark(self, plane: Plane, at: [f64; 2]) {
        let Some(layer) = self
            .annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.annotations.layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        let Some(coordinate_system) = layer.coordinate_system else {
            self.fail("The selected landmark layer has no coordinate-system metadata");
            return;
        };
        let cut = self.workspace.crosshair.get_untracked()[plane.axes().2] as f64;
        let native_xyz = self.annotation_pointer_xyz(plane, at);
        let position = if coordinate_system.axes.len() == 2 {
            LandmarkPosition::D2 {
                coordinates: [native_xyz[0], native_xyz[1]],
            }
        } else {
            LandmarkPosition::D3 {
                coordinates: native_xyz,
            }
        };
        let name = self
            .annotations
            .landmark_next_name
            .get_untracked()
            .trim()
            .to_owned();
        let landmark_type = self
            .annotations
            .landmark_type
            .get_untracked()
            .trim()
            .to_owned();
        self.add_annotation(Annotation {
            geometry: Geometry::Point(at),
            plane: AnnotationPlane::at(
                cut.round() as i32,
                self.workspace.timepoint.get_untracked() as i32,
            ),
            orthogonal_plane: plane,
            name: (!name.is_empty()).then_some(name),
            label: landmark_type.clone(),
            semantic: Some(newvolim_protocol::AnnotationSemantic::Landmark(
                LandmarkData {
                    landmark_id: String::new(),
                    coordinate_system,
                    position,
                    landmark_type: (!landmark_type.is_empty()).then_some(landmark_type),
                    description: None,
                    confidence: None,
                    enabled: true,
                },
            )),
            ..Annotation::default()
        });
    }

    pub(super) fn relocate_selected_landmark(self, plane: Plane, at: [f64; 2]) {
        let native = self.annotation_pointer_xyz(plane, at);
        let is_2d = self
            .active_annotations()
            .into_iter()
            .find(|a| Some(a.id) == self.annotations.selected.get_untracked())
            .is_some_and(|a| {
                matches!(
                    a.semantic,
                    Some(newvolim_protocol::AnnotationSemantic::Landmark(
                        LandmarkData {
                            position: LandmarkPosition::D2 { .. },
                            ..
                        }
                    ))
                )
            });
        if is_2d {
            self.edit_selected_annotation(|item| {
                if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
                    item.semantic.as_mut()
                {
                    landmark.position = LandmarkPosition::D2 {
                        coordinates: [native[0], native[1]],
                    };
                    item.geometry = Geometry::Point([native[0], native[1]]);
                }
            });
        } else {
            self.relocate_selected_landmark_xyz(native);
        }
    }

    pub(super) fn add_landmark_xyz(self, voxel_xyz: [f64; 3]) {
        let Some(layer) = self
            .annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.annotations.layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        let Some(coordinate_system) = layer.coordinate_system else {
            self.fail("The selected landmark layer has no coordinate-system metadata");
            return;
        };
        if coordinate_system.axes.len() != 3 {
            self.fail("A 3D surface cannot be stored in a two-dimensional landmark layer");
            return;
        }
        let name = self
            .annotations
            .landmark_next_name
            .get_untracked()
            .trim()
            .to_owned();
        let landmark_type = self
            .annotations
            .landmark_type
            .get_untracked()
            .trim()
            .to_owned();
        self.add_annotation(Annotation {
            geometry: Geometry::Point([voxel_xyz[0], voxel_xyz[1]]),
            plane: AnnotationPlane::at(
                voxel_xyz[2].round().max(0.0) as i32,
                self.workspace.timepoint.get_untracked() as i32,
            ),
            orthogonal_plane: Plane::Xy,
            name: (!name.is_empty()).then_some(name),
            label: landmark_type.clone(),
            semantic: Some(newvolim_protocol::AnnotationSemantic::Landmark(
                LandmarkData {
                    landmark_id: String::new(),
                    coordinate_system,
                    position: LandmarkPosition::D3 {
                        coordinates: voxel_xyz,
                    },
                    landmark_type: (!landmark_type.is_empty()).then_some(landmark_type),
                    description: None,
                    confidence: None,
                    enabled: true,
                },
            )),
            ..Annotation::default()
        });
    }

    pub(super) fn relocate_selected_landmark_xyz(self, voxel_xyz: [f64; 3]) {
        self.edit_selected_annotation(|item| {
            let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
                item.semantic.as_mut()
            else {
                return;
            };
            if landmark.coordinate_system.axes.len() != 3 {
                return;
            }
            landmark.position = LandmarkPosition::D3 {
                coordinates: voxel_xyz,
            };
            item.geometry = Geometry::Point([voxel_xyz[0], voxel_xyz[1]]);
            item.orthogonal_plane = Plane::Xy;
            item.plane.z = voxel_xyz[2].round().max(0.0) as i32;
        });
    }

    pub(super) fn request_landmark_surface_pick(self, pixel: [u32; 2], extent: [u32; 2]) {
        let owner_instance = self.annotations.instance.get_untracked();
        let pose_key = self.frame_presentation_key();
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let Some(landmark_layer) = self
            .annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == self.annotations.layer.get_untracked())
            .filter(|layer| layer.kind == AnnotationLayerKind::Landmark)
        else {
            self.fail("Select or create a landmark layer first");
            return;
        };
        if landmark_layer
            .coordinate_system
            .as_ref()
            .is_none_or(|coordinates| coordinates.axes.len() != 3)
        {
            self.fail("The selected landmark layer stores 2D coordinates and cannot receive a 3D surface point");
            return;
        }
        let isosurfaces = self.workspace.volume_channel_isosurfaces.get_untracked();
        let layers = self.workspace.layers.get_untracked();
        let owner_id = self.annotation_image().map(|l| l.layer_id);
        let targets = isosurfaces
            .into_iter()
            .filter_map(|((layer_id, channel), isosurface_value)| {
                if owner_id != Some(layer_id) {
                    return None;
                }
                let layer = layers
                    .iter()
                    .find(|layer| layer.layer_id == layer_id && layer.visible)?;
                layer
                    .channels
                    .iter()
                    .find(|candidate| candidate.source_index == channel && candidate.enabled)?;
                Some(LandmarkSurfaceTarget {
                    layer_id,
                    channel,
                    isosurface_value,
                })
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            self.fail(
                "Set at least one visible image channel to Isosurface, then click its surface",
            );
            return;
        }
        let Some(shape) = self.workspace.voxel_shape.get_untracked() else {
            self.fail("The volume geometry is not loaded yet");
            return;
        };
        let generation = self
            .annotations
            .landmark_pick_generation
            .get_value()
            .wrapping_add(1);
        self.annotations
            .landmark_pick_generation
            .set_value(generation);
        let request_id = format!("landmark-pick-{generation}");
        let relocate = self.annotations.tool.get_untracked() == AnnotationTool::LandmarkRelocate;
        let request = LandmarkSurfacePickRequest {
            request_id: request_id.clone(),
            width: extent[0],
            height: extent[1],
            pixel,
            orientation: self.camera.get_untracked().orientation,
            zoom: self.camera.get_untracked().zoom,
            focus_xyz: Some(normalized_focus_xyz(self.effective_volume_focus(), shape)),
            targets,
        };
        let url = landmark_surface_pick_url(&self.origin.get_untracked(), &dataset);
        self.annotations.landmark_pick_inflight.set(true);
        spawn_local(async move {
            let result = post_json::<LandmarkSurfacePickResponse, _>(&url, &request).await;
            if self.annotations.landmark_pick_generation.get_value() != generation {
                return;
            }
            self.annotations.landmark_pick_inflight.set(false);
            if self.annotations.instance.get_untracked() != owner_instance
                || self.dataset.get_untracked().as_ref() != Some(&dataset)
                || self.frame_presentation_key() != pose_key
            {
                return;
            }
            match result {
                Ok(hit) if hit.request_id == request_id => {
                    if relocate {
                        self.relocate_selected_landmark_xyz(hit.voxel_xyz);
                    } else {
                        self.add_landmark_xyz(hit.voxel_xyz);
                    }
                    self.annotations.tool.set(AnnotationTool::LandmarkSelect);
                    self.status.set(format!(
                        "Landmark placed at x {:.2}, y {:.2}, z {:.2}",
                        hit.voxel_xyz[0], hit.voxel_xyz[1], hit.voxel_xyz[2]
                    ));
                }
                Ok(_) => self.fail("Ignored a landmark pick reply for another request"),
                Err(message) => self.fail(format!("Landmark surface pick: {message}")),
            }
        });
    }

    pub(super) fn remove_annotation_layer(self) {
        let (Some(dataset), Some(id)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let layer = self
            .annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.id == id);
        if layer.as_ref().is_some_and(|layer| layer.dirty)
            && !window()
                .confirm_with_message(
                    "Unsaved annotations in this layer will be lost. Remove it from the session?",
                )
                .unwrap_or(false)
        {
            return;
        }
        let url = annotation_layer_url(&self.origin.get_untracked(), &dataset, id);
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    self.annotations.peers.update(|sources| {
                        if let Some(source) = sources
                            .iter_mut()
                            .find(|source| source.dataset_id == dataset)
                        {
                            source.layers.retain(|layer| layer.id != id);
                        }
                    });
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations
                        .layers
                        .update(|layers| layers.retain(|layer| layer.id != id));
                    self.select_annotation_layer(
                        self.annotations
                            .layers
                            .get_untracked()
                            .iter()
                            .find(|layer| {
                                (layer.kind == AnnotationLayerKind::Landmark)
                                    == (self.annotations.editor_active.get_untracked() == 0)
                            })
                            .map(|layer| layer.id),
                    );
                    self.annotations.styles.update_value(|styles| {
                        styles.remove(&id);
                    });
                    self.annotations.selected.set(None);
                    self.annotations
                        .undo
                        .update_value(|history| history.retain(|(layer, _)| *layer != id));
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn add_annotation(self, mut annotation: Annotation) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(layer_id) = self.annotations.layer.get_untracked() else {
            self.annotations
                .queued
                .update_value(|queue| queue.push(annotation));
            if self.annotations.create_inflight.get_value() {
                return;
            }
            self.annotations.create_inflight.set_value(true);
            spawn_local(async move {
                let url = annotation_layers_url(&origin, &dataset);
                let name = format!("manual_{}", js_sys::Date::now() as u64);
                match post_json::<AnnotationLayer, _>(&url, &serde_json::json!({"name": name}))
                    .await
                {
                    Ok(layer) => {
                        self.refresh_peer_annotations();
                        if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                            return;
                        }
                        self.select_annotation_layer(Some(layer.id));
                        self.set_annotation_layer_for(&dataset, layer);
                        let queued = self.annotations.queued.get_value();
                        self.annotations.queued.set_value(Vec::new());
                        for item in queued {
                            self.add_annotation(item);
                        }
                    }
                    Err(message) => self.fail(message),
                }
                self.annotations.create_inflight.set_value(false);
            });
            return;
        };
        self.remember_annotations();
        spawn_local(async move {
            let id = layer_id;
            if annotation.semantic.is_none() {
                annotation.label = self.annotations.class.get_untracked();
                annotation.object_type = self.annotations.object_type.get_untracked();
            }
            annotation.dense_region = self.annotations.dense_region.get_untracked()
                && matches!(
                    &annotation.geometry,
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                );
            if matches!(
                &annotation.geometry,
                Geometry::LineString(_) | Geometry::MultiLineString(_)
            ) {
                annotation.stroke_width = self.annotations.stroke_width.get_untracked();
            }
            let url = annotation_layer_url(&origin, &dataset, id);
            match post_json::<Annotation, _>(&url, &annotation).await {
                Ok(stored) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations.layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|layer| layer.id == id) {
                            layer.annotations.push(stored.clone());
                            layer.dirty = true;
                        }
                    });
                    self.annotations.selected.set(Some(stored.id));
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn update_annotation(self, annotation: Annotation) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer),
            annotation.id
        );
        spawn_local(async move {
            match put_json::<Annotation, _>(&url, &annotation).await {
                Ok(stored) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations.layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|item| item.id == layer) {
                            if let Some(item) = layer
                                .annotations
                                .iter_mut()
                                .find(|item| item.id == stored.id)
                            {
                                *item = stored;
                            }
                            layer.dirty = true;
                        }
                    });
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn delete_annotation(self, id: u64) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{id}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        self.remember_annotations();
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations.layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|item| item.id == layer) {
                            layer.annotations.retain(|item| item.id != id);
                            layer.dirty = true;
                        }
                    });
                    self.annotations.selected.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn save_annotations(self) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let Some(target) = self
            .annotations
            .layers
            .get_untracked()
            .into_iter()
            .find(|item| item.id == layer)
            .map(|item| item.save_target)
        else {
            return;
        };
        let url = format!(
            "{}/save-to",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match post_json::<AnnotationSaveReport, _>(&url, &serde_json::json!({"target": target}))
                .await
            {
                Ok(report) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.annotations.layers.update(|layers| {
                        if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                            item.dirty = false;
                        }
                    });
                    self.status.set(format!(
                        "Saved {} annotations as {} to {}{}",
                        report.rows,
                        report.format,
                        report.target,
                        if report.flattened > 0 {
                            format!("; {} shapes reduced to boxes", report.flattened)
                        } else {
                            String::new()
                        }
                    ));
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn set_annotation_visibility(self, visible: bool) {
        let Some(layer) = self.annotations.layer.get_untracked() else {
            return;
        };
        let key = format!(
            "annotation:{}:{}",
            self.annotations.instance.get_untracked(),
            layer
        );
        self.annotations.visibility.update(|m| {
            m.insert(key, visible);
        });
        self.annotations.layers.update(|layers| {
            if let Some(l) = layers.iter_mut().find(|l| l.id == layer) {
                l.visible = visible;
            }
        });
        self.request_volume();
    }

    pub(super) fn save_annotation_roi(self) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/save-roi",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match post_json::<RoiSaveReport, _>(&url, &serde_json::json!({})).await {
                Ok(report) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.status.set(format!(
                        "ROI table saved to {}; {} shapes reduced to boxes",
                        report.target, report.flattened
                    ));
                    self.refresh_annotations();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn import_annotation_roi(self, name: String) {
        let Some(dataset) = self.annotation_dataset_id() else {
            return;
        };
        let url = annotation_roi_import_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match post_json::<AnnotationLayer, _>(&url, &serde_json::json!({})).await {
                Ok(layer) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.select_annotation_layer(Some(layer.id));
                    self.set_annotation_layer_for(&dataset, layer);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn import_annotations(self, text: String) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/geojson",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        self.remember_annotations();
        spawn_local(async move {
            match put_geojson(&url, text).await {
                Ok(updated) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.set_annotation_layer_for(&dataset, updated);
                    self.annotations.selected.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn annotation_action(self, suffix: String) {
        let (Some(dataset), Some(layer)) = (
            self.annotation_dataset_id(),
            self.annotations.layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer),
            suffix
        );
        self.remember_annotations();
        spawn_local(async move {
            match post_empty(&url).await {
                Ok(()) => {
                    self.refresh_peer_annotations();
                    if self.annotation_dataset_id().as_deref() != Some(dataset.as_str()) {
                        return;
                    }
                    self.refresh_annotations();
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }
}
