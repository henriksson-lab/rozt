// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn refresh_features(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let tab_token = Some(request_identity.token);
        let url = features_url(&self.origin.get_untracked(), &dataset);
        self.measurements.feature_loading.set(true);
        self.update_busy();
        spawn_local(async move {
            match get_json::<FeatureManifest>(&url).await {
                Ok(manifest) => {
                    if !self.accepts_workspace_metadata(&request_identity) {
                        return;
                    }
                    self.features
                        .segmentations
                        .set(manifest.segmentations.clone());
                    let tracking = manifest.tracking.clone();
                    self.set_tracking_isolation(false);
                    self.features.tracking.set(tracking.clone());
                    self.features.selected_track.set(None);
                    self.features.track_lineage.set(None);
                    self.features.lineage_overview.set(Vec::new());
                    self.features
                        .trails
                        .set(PerPlane::from_fn(|_| PaneTrails::default()));
                    // Feature discovery can be refreshed while the user is working (for example
                    // when a job publishes output). Reconcile metadata by stable layer name;
                    // replacing the vector used to erase visibility, selection and 3D highlight
                    // a few seconds after the user changed them.
                    let mut previous = self
                        .features
                        .label_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    self.features.label_layers.set(
                        manifest
                            .labels
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut layer) = previous.remove(&summary.name) {
                                    layer.summary = summary;
                                    layer
                                } else {
                                    LabelUiState {
                                        summary,
                                        expanded: false,
                                        // Labels can be much larger than the image tiles. List
                                        // them initially, but load pixels only after enabling one.
                                        visible: false,
                                        opacity: 0.65,
                                        color_domain: None,
                                        outline: false,
                                        hover_outline: false,
                                        show_fragments: false,
                                        isolate: false,
                                        show_all_3d: false,
                                        all_3d_surface_only: false,
                                        all_3d_excludes_volume_boundary: false,
                                        shade_all_3d: true,
                                        highlight_selected_3d: true,
                                        selected_3d_color: None,
                                        shade_selected_3d: true,
                                        selected_surface_only: false,
                                        selected_surface_excludes_volume_boundary: false,
                                        selected: None,
                                        additional_selected: Vec::new(),
                                        review: None,
                                        toggled_only: false,
                                        segment_map: None,
                                        merge_pick: None,
                                    }
                                }
                            })
                            .collect(),
                    );
                    let object_colors = assign_distinct_colors(
                        manifest.objects.iter().map(|summary| summary.name.as_str()),
                        self.workspace
                            .layers
                            .get_untracked()
                            .into_iter()
                            .flat_map(|layer| layer.channels)
                            .map(|channel| channel.color_srgb),
                    );
                    let mut previous_objects = self
                        .measurements
                        .object_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    self.measurements.object_layers.set(
                        manifest
                            .objects
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut layer) = previous_objects.remove(&summary.name) {
                                    let old_filters = layer
                                        .summary
                                        .columns
                                        .iter()
                                        .zip(layer.filters.iter().copied())
                                        .map(|(column, filter)| (column.name.clone(), filter))
                                        .collect::<HashMap<_, _>>();
                                    layer.filters = summary
                                        .columns
                                        .iter()
                                        .map(|column| {
                                            old_filters.get(&column.name).copied().flatten()
                                        })
                                        .collect();
                                    layer.summary = summary;
                                    return layer;
                                }
                                let filters = vec![None; summary.columns.len()];
                                let size_by = default_size_column(&summary);
                                // A detections table is coloured by track, in the colours of
                                // its track-label layer.
                                let track_column = tracking
                                    .iter()
                                    .find(|set| set.detections == summary.name)
                                    .and_then(|set| {
                                        summary
                                            .columns
                                            .iter()
                                            .position(|column| column.name == set.track_column)
                                    });
                                ObjectUiState {
                                    color: object_colors[&summary.name],
                                    summary,
                                    expanded: false,
                                    visible: false,
                                    opacity: 0.9,
                                    size: 7.0,
                                    slab: 8.0,
                                    color_by: track_column,
                                    categorical: track_column.is_some(),
                                    size_by,
                                    filters,
                                    plane_points: PerPlane::from_fn(|_| Vec::new()),
                                    plane_totals: PerPlane::from_fn(|_| 0),
                                    plane_too_dense: PerPlane::from_fn(|_| false),
                                    plane_decimated: PerPlane::from_fn(|_| false),
                                    selected: None,
                                    isolate_selected_3d: false,
                                    review: None,
                                    display_mode: ObjectDisplayMode::All,
                                }
                            })
                            .collect(),
                    );
                    let mut previous_tables = self
                        .measurements
                        .measurement_tables
                        .get_untracked()
                        .into_iter()
                        .map(|table| (table.summary.name.clone(), table))
                        .collect::<HashMap<_, _>>();
                    self.measurements.measurement_tables.set(
                        manifest
                            .tables
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut table) = previous_tables.remove(&summary.name) {
                                    table.summary = summary;
                                    table
                                } else {
                                    MeasurementUiState {
                                        summary,
                                        expanded: false,
                                        color_by: None,
                                        filter: None,
                                    }
                                }
                            })
                            .collect(),
                    );
                    self.measurements
                        .feature_generation
                        .update(|value| *value = value.wrapping_add(1));
                    self.refresh_object_reviews();
                    self.refresh_label_reviews();
                    self.refresh_segment_maps(false);
                    self.refresh_segmentation_trash();
                    request_animation_frame(move || {
                        if self.accepts_workspace_metadata(&request_identity) {
                            self.measurements.feature_loading.set(false);
                            self.update_busy();
                            self.try_apply_pending_shared_view();
                            self.finish_tab_metadata(&dataset, tab_token, MetadataPart::Features);
                        }
                    });
                }
                Err(message) => {
                    if self.accepts_workspace_metadata(&request_identity) {
                        self.measurements.feature_loading.set(false);
                        self.update_busy();
                        self.fail_tab_metadata(&dataset, tab_token, MetadataPart::Features);
                        self.fail(format!("feature layers: {message}"));
                    }
                }
            }
        });
    }

    pub(super) fn refresh_object_reviews(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        for name in self
            .measurements
            .object_layers
            .get_untracked()
            .into_iter()
            .map(|layer| layer.summary.name)
        {
            let url = object_review_url(&origin, &dataset, &name);
            let identity = identity.clone();
            spawn_local(async move {
                match get_json::<ReviewSummary>(&url).await {
                    Ok(review) if self.accepts_workspace_request(&identity) => {
                        let changed = self
                            .measurements
                            .object_layers
                            .get_untracked()
                            .iter()
                            .find(|layer| layer.summary.name == name)
                            .is_some_and(|layer| {
                                layer
                                    .review
                                    .as_ref()
                                    .is_none_or(|old| old.revision < review.revision)
                            });
                        if !changed {
                            return;
                        }
                        self.measurements.object_layers.update(|layers| {
                            if let Some(layer) =
                                layers.iter_mut().find(|layer| layer.summary.name == name)
                            {
                                layer.review = Some(review);
                            }
                        });
                        self.reload_object_layer(name.clone());
                        self.tile_generation
                            .update(|value| *value = value.wrapping_add(1));
                    }
                    Ok(_) => {}
                    Err(message) if self.accepts_workspace_request(&identity) => {
                        self.fail(format!("object review: {message}"));
                    }
                    Err(_) => {}
                }
            });
        }
    }

    pub(super) fn refresh_label_reviews(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let labels = self
            .features
            .segmentations
            .get_untracked()
            .into_iter()
            .filter(|result| result.objects.is_none())
            .filter_map(|result| result.label)
            .collect::<Vec<_>>();
        for name in labels {
            let url = label_review_url(&origin, &dataset, &name);
            let identity = identity.clone();
            spawn_local(async move {
                if let Ok(review) = get_json::<ReviewSummary>(&url).await {
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    let changed = self
                        .features
                        .label_layers
                        .get_untracked()
                        .iter()
                        .find(|layer| layer.summary.name == name)
                        .is_some_and(|layer| {
                            layer
                                .review
                                .as_ref()
                                .is_none_or(|old| old.revision < review.revision)
                        });
                    if !changed {
                        return;
                    }
                    self.features.label_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(review);
                        }
                    });
                    self.tile_generation
                        .update(|value| *value = value.wrapping_add(1));
                }
            });
        }
    }

    /// Fetch every label's segment map status (`visible_only`: just the visible labels that
    /// have a map, for the periodic multi-client refresh). The revision is part of the tile URL,
    /// so a changed map redraws its tiles.
    pub(super) fn refresh_segment_maps(self, visible_only: bool) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let names = self
            .features
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| !visible_only || layer.visible)
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        for name in names {
            let url = segment_map_url(&origin, &dataset, &name);
            let identity = identity.clone();
            spawn_local(async move {
                if let Ok(status) = get_json::<SegmentMapStatus>(&url).await {
                    if self.accepts_workspace_request(&identity) {
                        self.commit_segment_map_status(&identity, &name, status);
                    }
                }
            });
        }
    }

    /// Commit a response only into the workspace which issued its request.
    ///
    /// Keeping the authority check at the write boundary makes it impossible for an async caller
    /// to accidentally apply a same-named label response after the active dataset has changed.
    pub(super) fn commit_segment_map_status(
        self,
        identity: &WorkspaceRequestIdentity,
        name: &str,
        status: SegmentMapStatus,
    ) -> bool {
        if !self.accepts_workspace_request(identity) {
            return false;
        }
        let Some(current) = self
            .features
            .label_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .map(|layer| layer.segment_map.clone())
        else {
            return false;
        };
        if current
            .as_ref()
            .is_some_and(|old| old.revision > status.revision)
        {
            return false;
        }
        if current.as_ref() == Some(&status) {
            return true;
        }
        self.features.label_layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == name) {
                // The selection names a segment id that an edit may have retired.
                if layer.segment_map.as_ref().is_some_and(|old| {
                    (old.present || status.present) && old.revision != status.revision
                }) {
                    layer.selected = None;
                    layer.additional_selected.clear();
                }
                if let Some(graph) = &layer.summary.identity_graph {
                    let partition_relations = graph
                        .relations
                        .iter()
                        .filter(|relation| relation.kind == ngff_label_map::RelationKind::Partition)
                        .map(|relation| relation.name.as_str())
                        .collect::<std::collections::BTreeSet<_>>();
                    for generation in layer.summary.identity_generations.values_mut() {
                        for component in &mut generation.0 {
                            if partition_relations.contains(component.relation.as_str()) {
                                component.revision = status.revision;
                            }
                        }
                    }
                }
                layer.segment_map = Some(status);
            }
        });
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
        true
    }

    /// The label's segment map revision to put in tile URLs.
    pub(super) fn segment_map_revision(layer: &LabelUiState) -> Option<u64> {
        layer
            .segment_map
            .as_ref()
            .and_then(|status| (status.revision > 0).then_some(status.revision))
    }

    pub(super) fn identity_generation(layer: &LabelUiState) -> Option<&ngff_label_map::Generation> {
        let target = layer.color_domain.as_ref().or_else(|| {
            layer
                .summary
                .identity_graph
                .as_ref()
                .map(|graph| &graph.default_display_domain)
        })?;
        layer.summary.identity_generations.get(target)
    }

    pub(super) fn selection_generation(
        layer: &LabelUiState,
        selected: &LabelInspection,
    ) -> Option<ngff_label_map::Generation> {
        selected
            .display_entity
            .as_ref()
            .and_then(|entity| layer.summary.identity_generations.get(&entity.domain))
            .or_else(|| Self::identity_generation(layer))
            .cloned()
    }

    /// Merge segments `a` and `b` of label `name` at the revision this client last saw.
    pub(super) fn merge_segments(self, name: String, a: u64, b: u64) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let expected_revision = self
            .features
            .label_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision))
            .unwrap_or(0);
        let url = format!(
            "{}/merge",
            segment_map_url(&self.origin.get_untracked(), &dataset, &name)
        );
        spawn_local(async move {
            let request = SegmentMergeRequest {
                expected_revision,
                a,
                b,
            };
            match post_json::<SegmentMapEditResponse, _>(&url, &request).await {
                Ok(response) => {
                    self.commit_segment_map_status(&identity, &name, response.status);
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("merge {a} + {b}: {message}"));
                    self.refresh_segment_maps(false);
                }
                Err(_) => {}
            }
        });
    }

    /// Undo the latest live edit of label `name`'s segment map.
    pub(super) fn undo_segment_map(self, name: String) {
        let (Some(identity), Some(expected_revision)) = (
            self.workspace_request_identity(),
            self.features
                .label_layers
                .get_untracked()
                .iter()
                .find(|layer| layer.summary.name == name)
                .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision)),
        ) else {
            return;
        };
        let dataset = identity.route_name.clone();
        let url = format!(
            "{}/undo",
            segment_map_url(&self.origin.get_untracked(), &dataset, &name)
        );
        spawn_local(async move {
            match post_json::<SegmentMapEditResponse, _>(
                &url,
                &SegmentUndoRequest { expected_revision },
            )
            .await
            {
                Ok(response) => {
                    self.commit_segment_map_status(&identity, &name, response.status);
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(format!("undo merge: {message}"));
                    self.refresh_segment_maps(false);
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn mutate_label_review(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(layer) = self
            .features
            .label_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let timepoint = self.workspace.timepoint.get_untracked();
        let entities = layer
            .summary
            .identity_graph
            .as_ref()
            .and_then(|graph| {
                let domain = graph.default_display_domain.clone();
                let scope = graph.domains.get(&domain)?.scope;
                Some(
                    ids.iter()
                        .copied()
                        .map(|local_id| ngff_label_map::EntityKey {
                            domain: domain.clone(),
                            id: match scope {
                                ngff_label_map::IdScope::Dataset => {
                                    ngff_label_map::ScopedId::dataset(local_id)
                                }
                                ngff_label_map::IdScope::Timepoint => {
                                    ngff_label_map::ScopedId::at_time(timepoint, local_id)
                                }
                            },
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let url = label_review_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match patch_json::<ReviewSummary, _>(
                &url,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.features.label_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                        }
                    });
                    self.tile_generation
                        .update(|value| *value = value.wrapping_add(1));
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message);
                    self.refresh_label_reviews();
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn mutate_object_review(
        self,
        name: String,
        ids: Vec<u64>,
        operation: ReviewOperation,
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(layer) = self
            .measurements
            .object_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let entities = layer
            .summary
            .identity_domain
            .as_ref()
            .map(|domain| {
                ids.iter()
                    .copied()
                    .map(|local_id| ngff_label_map::EntityKey {
                        domain: domain.clone(),
                        id: ngff_label_map::ScopedId::dataset(local_id),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let deleted_id = (operation == ReviewOperation::Delete)
            .then(|| ids.first().copied())
            .flatten();
        let url = object_review_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match patch_json::<ReviewSummary, _>(
                &url,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.measurements.object_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                            layer.selected = None;
                        }
                    });
                    self.reload_object_layer(name.clone());
                    self.measurements
                        .feature_generation
                        .update(|value| *value = value.wrapping_add(1));
                    if let Some(id) = deleted_id {
                        self.measurements
                            .review_undo_toast
                            .set(Some((name.clone(), id)));
                    } else if operation == ReviewOperation::Restore {
                        self.measurements.review_undo_toast.set(None);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message);
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn trash_segmentation(self, name: String) {
        let segmentation = self
            .features
            .segmentations
            .get_untracked()
            .into_iter()
            .find(|segmentation| segmentation.name == name);
        let contents = segmentation
            .map(|segmentation| {
                let mut groups = Vec::new();
                if let Some(label) = segmentation.label {
                    groups.push(format!("labels/{label}"));
                }
                if let Some(objects) = segmentation.objects {
                    groups.push(format!("tables/{objects} (including review state)"));
                }
                groups.join(" and ")
            })
            .filter(|groups| !groups.is_empty())
            .unwrap_or_else(|| "its label, object, and review groups".into());
        if !window()
            .confirm_with_message(&format!(
                "Move segmentation result ‘{name}’ to this dataset's trash?\n\nThis moves {contents}."
            ))
            .unwrap_or(false)
        {
            return;
        }
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    if self
                        .measurements
                        .gate_editor
                        .get_untracked()
                        .is_some_and(|editor| editor.object_name == name)
                    {
                        self.close_gate_editor();
                    }
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn refresh_segmentation_trash(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_trash_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            match get_json::<Vec<TrashEntry>>(&url).await {
                Ok(entries) => self.features.segmentation_trash.set(entries),
                Err(message) => self.fail(format!("segmentation trash: {message}")),
            }
        });
    }

    pub(super) fn restore_segmentation(self, id: String) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_restore_url(&self.origin.get_untracked(), &dataset, &id);
        spawn_local(async move {
            match post_json::<TrashEntry, _>(&url, &()).await {
                Ok(_) => {
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn open_gate_editor(self, name: String) {
        let Some(layer) = self
            .measurements
            .object_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let numeric = gateable_columns(&layer, &self.features.tracking.get_untracked());
        let Some(x) = numeric.first().cloned() else {
            self.fail("gating requires a numeric column");
            return;
        };
        let y = numeric.get(1).cloned().or_else(|| Some(x.clone()));
        self.measurements.gate_polygon_draft.set(Vec::new());
        self.measurements.gate_editor.set(Some(GateEditorState {
            object_name: name,
            kind: GatePlotKind::Histogram,
            x,
            y,
            color: None,
            lut: MeasurementLut::default(),
            gate: GateDefinition::default(),
            response: None,
            loading: true,
            error: None,
        }));
        let current_preset = self.pane_preset.get_untracked();
        if !matches!(
            current_preset,
            PanePreset::VolumeGate | PanePreset::TwoDGate
        ) {
            self.previous_preset.set_value(Some(current_preset));
            if self
                .workspace
                .voxel_shape
                .get_untracked()
                .is_some_and(|shape| shape[2] > 1)
            {
                self.view_mode.set(ViewMode::Grid);
                self.pane_preset.set(PanePreset::VolumeGate);
            } else {
                self.view_mode.set(ViewMode::Xy);
                self.pane_preset.set(PanePreset::TwoDGate);
            }
        }
        self.relayout();
        self.request_gate_plot();
    }

    pub(super) fn close_gate_editor(self) {
        self.measurements.gate_editor.set(None);
        self.measurements.gate_polygon_draft.set(Vec::new());
        self.measurements.object_layers.update(|layers| {
            for layer in layers {
                if layer.display_mode == ObjectDisplayMode::Gated {
                    layer.display_mode = ObjectDisplayMode::All;
                }
            }
        });
        let fallback = if self
            .workspace
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] > 1)
        {
            PanePreset::VolumeReview
        } else {
            PanePreset::TwoDReview
        };
        self.set_pane_preset(self.previous_preset.get_value().unwrap_or(fallback));
        self.previous_preset.set_value(None);
    }

    pub(super) fn request_gate_plot(self) {
        let (Some(dataset), Some(editor)) = (
            self.dataset.get_untracked(),
            self.measurements.gate_editor.get_untracked(),
        ) else {
            return;
        };
        let generation = self
            .measurements
            .gate_generation
            .get_value()
            .wrapping_add(1);
        self.measurements.gate_generation.set_value(generation);
        if let Some(previous) = self.measurements.gate_abort.get_value() {
            previous.abort();
        }
        let controller = match web_sys::AbortController::new() {
            Ok(controller) => controller,
            Err(_) => return,
        };
        self.measurements
            .gate_abort
            .set_value(Some(controller.clone()));
        self.measurements.gate_editor.update(|state| {
            if let Some(state) = state {
                state.loading = true;
                state.error = None;
            }
        });
        let url = object_gate_plot_url(&self.origin.get_untracked(), &dataset, &editor.object_name);
        let request = GatePlotRequest {
            kind: editor.kind,
            x: editor.x,
            y: (editor.kind == GatePlotKind::Scatter).then_some(editor.y.unwrap_or_default()),
            color: (editor.kind == GatePlotKind::Scatter)
                .then_some(editor.color)
                .flatten(),
            x_range: None,
            bins: 64,
            gate: editor.gate,
        };
        spawn_local(async move {
            let result =
                post_json_abortable::<GatePlotResponse, _>(&url, &request, &controller.signal())
                    .await;
            if self.measurements.gate_generation.get_value() != generation {
                return;
            }
            self.measurements.gate_editor.update(|state| {
                if let Some(state) = state {
                    state.loading = false;
                    match result {
                        Ok(response) => state.response = Some(response),
                        Err(message) => state.error = Some(message),
                    }
                }
            });
            self.measurements.gate_abort.set_value(None);
            self.measurements
                .feature_generation
                .update(|value| *value = value.wrapping_add(1));
        });
    }

    pub(super) fn schedule_gate_plot(self) {
        let generation = self
            .measurements
            .gate_generation
            .get_value()
            .wrapping_add(1);
        self.measurements.gate_generation.set_value(generation);
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.loading = true;
                editor.error = None;
            }
        });
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(100).await;
            if self.measurements.gate_generation.get_value() == generation {
                self.request_gate_plot();
            }
        });
    }

    pub(super) fn apply_gate_to_review(self, operation: GateReviewOperation) {
        let (Some(identity), Some(editor)) = (
            self.workspace_request_identity(),
            self.measurements.gate_editor.get_untracked(),
        ) else {
            return;
        };
        let dataset = identity.route_name.clone();
        let Some(review) = self
            .measurements
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == editor.object_name)
            .and_then(|layer| layer.review.clone())
        else {
            return;
        };
        let name = editor.object_name;
        let evaluate_url = object_gate_evaluate_url(&self.origin.get_untracked(), &dataset, &name);
        let url = object_review_from_gate_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            let evaluated = match post_json::<GateEvaluateResponse, _>(
                &evaluate_url,
                &GateEvaluateRequest {
                    gate: editor.gate.clone(),
                },
            )
            .await
            {
                Ok(evaluated) if self.accepts_workspace_request(&identity) => evaluated,
                Ok(_) => return,
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message);
                    return;
                }
                Err(_) => return,
            };
            if evaluated.review_revision != review.revision {
                self.fail("Review state changed while evaluating the gate; try again.");
                self.refresh_object_reviews();
                return;
            }
            let changed = evaluated.changed_if_replaced;
            if operation == GateReviewOperation::Replace
                && changed >= 1_000
                && !window()
                    .confirm_with_message(&format!(
                        "Replace the toggled population with {} gated objects? This changes at least {changed} objects.",
                        evaluated.matching
                    ))
                    .unwrap_or(false)
            {
                return;
            }
            match post_json::<ReviewSummary, _>(
                &url,
                &GateReviewMutation {
                    expected_revision: review.revision,
                    gate: None,
                    gate_token: Some(evaluated.gate_token),
                    operation,
                },
            )
            .await
            {
                Ok(updated) if self.accepts_workspace_request(&identity) => {
                    self.measurements.object_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                        }
                    });
                    self.reload_object_layer(name.clone());
                    self.request_gate_plot();
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message);
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn export_objects(self, name: String, population: ExportPopulation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let gate = (matches!(population, ExportPopulation::Gated))
            .then(|| self.measurements.gate_editor.get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        if matches!(population, ExportPopulation::Gated) && gate.is_none() {
            self.fail("Open a gate for this segmentation before exporting gated objects.");
            return;
        }
        let url = object_export_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match post_bytes(&url, &ExportRequest { population, gate }).await {
                Ok(bytes) => {
                    if let Err(message) = download_bytes(&bytes, &format!("{name}-objects.csv")) {
                        self.fail(message);
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn set_gate_kind(self, kind: GatePlotKind) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.kind = kind;
            }
        });
        self.request_gate_plot();
    }

    pub(super) fn set_gate_axis(self, axis: usize, column: String) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if axis == 0 {
                    editor.x = column;
                } else {
                    editor.y = Some(column);
                }
            }
        });
        self.request_gate_plot();
    }

    pub(super) fn set_gate_color(self, column: String) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.color = (!column.is_empty()).then_some(column);
            }
        });
        self.request_gate_plot();
    }

    pub(super) fn set_gate_lut(self, lut: MeasurementLut) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.lut = lut;
            }
        });
    }

    pub(super) fn set_range_gate(self, endpoint: usize, value: f64, additive: bool) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                let fallback = editor
                    .response
                    .as_ref()
                    .map(|response| response.x_range)
                    .unwrap_or([value, value]);
                let mut range = editor
                    .gate
                    .all
                    .iter()
                    .find_map(|clause| match clause {
                        GateClause::Range { range } if range.column == editor.x => {
                            Some([range.min, range.max])
                        }
                        _ => None,
                    })
                    .unwrap_or(fallback);
                range[endpoint] = value;
                let column = editor.x.clone();
                if additive {
                    editor.gate.all.retain(|clause| {
                        !matches!(clause, GateClause::Range { range } if range.column == column)
                    });
                } else {
                    editor.gate.all.clear();
                }
                editor.gate.all.push(GateClause::Range {
                    range: RangeGate {
                        column,
                        min: range[0].min(range[1]),
                        max: range[0].max(range[1]),
                    },
                });
            }
        });
        self.schedule_gate_plot();
    }

    pub(super) fn set_polygon_gate(self, vertices: Vec<[f64; 2]>, additive: bool) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if let Some(y) = editor.y.clone() {
                    let x = editor.x.clone();
                    if additive {
                        editor.gate.all.retain(|clause| {
                            !matches!(clause, GateClause::Polygon { polygon } if polygon.x == x && polygon.y == y)
                        });
                    } else {
                        editor.gate.all.clear();
                    }
                    editor.gate.all.push(GateClause::Polygon {
                        polygon: PolygonGate { x, y, vertices },
                    });
                }
            }
        });
        self.schedule_gate_plot();
    }

    pub(super) fn remove_gate_clause(self, index: usize) {
        self.measurements.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if index < editor.gate.all.len() {
                    editor.gate.all.remove(index);
                }
            }
        });
        self.schedule_gate_plot();
    }

    pub(super) fn centre_object(self, centroid: [f64; 3]) {
        self.set_focus(centroid);
        if self.uses_plane_tile_cache() {
            self.tile_generation
                .update(|value| *value = value.wrapping_add(1));
        }
    }

    pub(super) fn select_and_centre_object(self, name: String, id: u64, centroid: [f64; 3]) {
        self.centre_object(centroid);
        self.inspect_object_id(name, id);
    }

    pub(super) fn inspect_object_id(self, name: String, id: u64) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = object_item_url(&self.origin.get_untracked(), &dataset, &name, id);
        spawn_local(async move {
            match get_json::<serde_json::Value>(&url).await {
                Ok(item) => self.store_selected_object(&name, item),
                Err(message) => self.fail(format!("object inspection: {message}")),
            }
        });
    }

    /// Keep object selection in one place so every selection route updates the slice highlight
    /// and, when requested, the isolated 3D overlay from the same typed identity.
    pub(super) fn store_selected_object(self, name: &str, item: serde_json::Value) {
        let isolate = self
            .measurements
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .is_some_and(|layer| layer.isolate_selected_3d);
        self.measurements.object_layers.update(|layers| {
            for layer in layers {
                if layer.summary.name == name {
                    layer.selected = Some(item.clone());
                } else {
                    layer.selected = None;
                    layer.isolate_selected_3d = false;
                }
            }
        });
        if let Some(id) = self
            .measurements
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(selected_object_id)
        {
            self.status.set(format!("Selected {name} · ID {id}"));
            // A segmentation result can expose both a label image and its measurement table.
            // Their declared identity contract means selecting either representation selects the
            // same biological object; keep the mask editor and 3D mask highlight in sync.
            if let Some(label) = self
                .features
                .segmentations
                .get_untracked()
                .into_iter()
                .find(|result| result.reviewable && result.objects.as_deref() == Some(name))
                .and_then(|result| result.label)
            {
                self.select_proof_segment(label, id);
            }
        }
        if isolate {
            self.measurements.object_marker_cache.set_value(None);
            self.request_volume();
        }
    }

    pub(super) fn load_plane_objects(self, plane: Plane, bounds: [f64; 6]) {
        self.measurements
            .last_plane_object_bounds
            .update_value(|stored| *stored.get_mut(plane) = Some(bounds));
        self.load_trails(plane, bounds);
        for name in self
            .measurements
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
            .map(|layer| layer.summary.name)
        {
            self.load_object_layer(name, bounds, 140, plane);
        }
        // 3D markers cover the whole dataset, independent of the triggering 2D viewport.
        let key = format!(
            "{}#{}",
            serde_json::to_string(&self.object_overlay_requests()).unwrap_or_default(),
            self.measurements.feature_generation.get_untracked()
        );
        if self.measurements.last_overlay_key.get_value() != key {
            self.measurements.last_overlay_key.set_value(key);
            self.request_volume();
        }
    }

    pub(super) fn reload_object_layer(self, name: String) {
        // A review edit changes which objects the 3D markers show as well.
        self.measurements.object_marker_cache.set_value(None);
        self.request_volume();
        for (plane, bounds) in self
            .measurements
            .last_plane_object_bounds
            .get_value()
            .iter()
        {
            if let Some(bounds) = *bounds {
                self.load_object_layer(name.clone(), bounds, 0, plane);
            }
        }
    }

    pub(super) fn load_object_layer(
        self,
        name: String,
        bounds: [f64; 6],
        delay_ms: u32,
        plane: Plane,
    ) {
        let (Some(dataset), origin, Some(layer)) = (
            self.dataset.get_untracked(),
            self.origin.get_untracked(),
            self.measurements
                .object_layers
                .get_untracked()
                .into_iter()
                .find(|layer| layer.visible && layer.summary.name == name),
        ) else {
            return;
        };
        let generation_key = format!("{name}#{}", plane.route_token());
        let generation =
            self.measurements
                .object_query_generations
                .try_update_value(|generations| {
                    let generation = generations.entry(generation_key.clone()).or_default();
                    *generation = generation.wrapping_add(1);
                    *generation
                });
        let gate = (layer.display_mode == ObjectDisplayMode::Gated)
            .then(|| self.measurements.gate_editor.get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        let url = objects_url(
            &origin,
            &dataset,
            &name,
            bounds,
            layer.display_mode == ObjectDisplayMode::Toggled,
            gate.as_ref(),
            layer
                .summary
                .timepoints
                .map(|_| self.workspace.timepoint.get_untracked()),
        );
        spawn_local(async move {
            if delay_ms > 0 {
                gloo_timers::future::TimeoutFuture::new(delay_ms).await;
            }
            let current = || {
                self.measurements
                    .object_query_generations
                    .get_value()
                    .get(&generation_key)
                    .copied()
                    == generation
            };
            if !current() {
                return;
            }
            match get_json::<ObjectQueryResult>(&url).await {
                Ok(mut result) if current() => self.measurements.object_layers.update(|layers| {
                    if let Some(layer) = layers.iter_mut().find(|v| v.summary.name == name) {
                        if let Some((index, ids)) =
                            self.tracking_point_filter(&name, &layer.summary.columns)
                        {
                            result.points.retain(|p| {
                                p.values
                                    .get(index)
                                    .copied()
                                    .flatten()
                                    .is_some_and(|v| ids.contains(&(v as u64)))
                            });
                        }
                        if self.features.trail_settings.get_untracked().selected_only {
                            result.total = result.points.len();
                        }
                        *layer.plane_points.get_mut(plane) = result.points;
                        *layer.plane_totals.get_mut(plane) = result.total;
                        *layer.plane_too_dense.get_mut(plane) = result.too_dense;
                        *layer.plane_decimated.get_mut(plane) = result.decimated;
                    }
                }),
                Ok(_) => {}
                Err(message) if current() => self.fail(format!("objects {name}: {message}")),
                Err(_) => {}
            }
        });
    }

    pub(super) fn inspect_features(
        self,
        xyz: [u32; 3],
        plane: Plane,
        at: [f64; 2],
        world_per_screen: f64,
        additive: bool,
    ) {
        let [x, y, z] = xyz;
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        if !additive {
            self.features.label_layers.update(|layers| {
                for layer in layers {
                    layer.selected = None;
                    layer.additional_selected.clear();
                }
            });
        }
        for layer in self
            .features
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible && label_supports_plane(v.summary.shape_xyz, plane))
        {
            let name = layer.summary.name.clone();
            let url = label_value_url(
                &origin,
                &dataset,
                &name,
                x,
                y,
                z,
                self.workspace.timepoint.get_untracked(),
            );
            spawn_local(async move {
                match get_json::<LabelInspection>(&url).await {
                    Ok(value) => {
                        if self.proof_click(&name, &value, xyz, additive) {
                            return;
                        }
                        self.select_track_from_label(&name, value.id);
                        let selected_id = value.id;
                        let is_active_proof_layer = self
                            .proof_layer()
                            .is_some_and(|layer| layer.summary.name == name);
                        let mut merge = None;
                        let mut selected_after = None;
                        self.features.label_layers.update(|layers| {
                            if let Some(layer) = layers.iter_mut().find(|v| v.summary.name == name)
                            {
                                // The merge tool consumes clicks on segments (not background).
                                if value.id != 0 {
                                    match layer.merge_pick {
                                        Some(MergePick::First) => {
                                            layer.merge_pick = Some(MergePick::Second(value.id))
                                        }
                                        Some(MergePick::Second(first)) if first != value.id => {
                                            layer.merge_pick = None;
                                            merge = Some((first, value.id));
                                        }
                                        _ => {}
                                    }
                                }
                                layer.select_inspection(value, additive);
                                selected_after = layer.selected.as_ref().map(|value| value.id);
                            }
                        });
                        if let Some((a, b)) = merge {
                            self.merge_segments(name.clone(), a, b);
                        }
                        if is_active_proof_layer && merge.is_none() && additive {
                            self.sync_proof_selection_target(&name, selected_after);
                            self.measurements
                                .feature_generation
                                .update(|v| *v = v.wrapping_add(1));
                            self.measurements.object_marker_cache.set_value(None);
                            self.request_volume();
                        } else if is_active_proof_layer && merge.is_none() {
                            // Ordinary label inspection and the Edit mask Select tool must feed
                            // the same selection state. This also fetches the fragment count and
                            // refreshes an enabled 3D highlight.
                            self.select_proof_segment(name.clone(), selected_id);
                        } else {
                            self.measurements
                                .feature_generation
                                .update(|v| *v = v.wrapping_add(1));
                            if self
                                .features
                                .label_layers
                                .get_untracked()
                                .iter()
                                .any(|layer| {
                                    layer.summary.name == name && layer.highlight_selected_3d
                                })
                            {
                                self.measurements.object_marker_cache.set_value(None);
                                self.request_volume();
                            }
                        }
                    }
                    Err(message) => self.fail(format!("label inspection: {message}")),
                }
            });
        }
        let mut nearest = None::<(f64, String, usize)>;
        for layer in self
            .measurements
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible)
        {
            let points = layer.plane_points.get(plane);
            let (h_axis, v_axis, _) = plane.axes();
            for point in points {
                let coordinates = [point.x, point.y, point.z];
                let distance = (coordinates[h_axis] - at[0]).hypot(coordinates[v_axis] - at[1]);
                if distance <= layer.size * world_per_screen
                    && nearest.as_ref().is_none_or(|v| distance < v.0)
                {
                    nearest = Some((distance, layer.summary.name.clone(), point.row));
                }
            }
        }
        if let Some((_, name, row)) = nearest {
            let url = object_row_url(&origin, &dataset, &name, row);
            spawn_local(async move {
                match get_json::<serde_json::Value>(&url).await {
                    Ok(value) => {
                        self.select_track_from_object(&name, &value);
                        self.store_selected_object(&name, value);
                    }
                    Err(message) => self.fail(format!("object inspection: {message}")),
                }
            })
        }
    }

    pub(super) fn inspect_hovered_labels(self, plane: Plane, xyz: [u32; 3]) {
        let [x, y, z] = xyz;
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let names = self
            .features
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        let generation = self
            .features
            .label_hover_generation
            .get_value()
            .wrapping_add(1);
        self.features.label_hover_generation.set_value(generation);
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(60).await;
            if self.features.label_hover_generation.get_value() != generation {
                return;
            }
            self.features.hovered_label_position.set(Some((plane, xyz)));
            for name in names {
                let url = label_value_url(
                    &origin,
                    &dataset,
                    &name,
                    x,
                    y,
                    z,
                    self.workspace.timepoint.get_untracked(),
                );
                spawn_local(async move {
                    let Ok(value) = get_json::<LabelInspection>(&url).await else {
                        if self.features.label_hover_generation.get_value() == generation {
                            self.features
                                .hovered_labels
                                .update(|labels| labels.retain(|(layer, _)| layer != &name));
                        }
                        return;
                    };
                    if self.features.label_hover_generation.get_value() != generation {
                        return;
                    }
                    self.features.hovered_labels.update(|labels| {
                        labels.retain(|(layer, _)| layer != &name);
                        if value.id != 0 {
                            labels.push((name, value));
                            labels.sort_by(|a, b| a.0.cmp(&b.0));
                        }
                    });
                });
            }
        });
    }

    pub(super) fn open_label_context(self, x: u32, y: u32, z: u32, client: [i32; 2]) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let segmentations = self.features.segmentations.get_untracked();
        for label in self
            .features
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let has_map = label.summary.has_segment_map
                || label.segment_map.as_ref().is_some_and(|m| m.present);
            let objects = match segmentations
                .iter()
                .find(|result| result.label.as_deref() == Some(&label.summary.name))
            {
                Some(result) => result.objects.clone(),
                None if has_map => None,
                None => continue,
            };
            let label_name = label.summary.name.clone();
            let value_url = label_value_url(
                &origin,
                &dataset,
                &label.summary.name,
                x,
                y,
                z,
                self.workspace.timepoint.get_untracked(),
            );
            let item_origin = origin.clone();
            let item_dataset = dataset.clone();
            spawn_local(async move {
                let Ok(label) = get_json::<LabelInspection>(&value_url).await else {
                    return;
                };
                if label.id == 0 {
                    return;
                }
                let proof = has_map.then(|| ProofContext {
                    layer: label_name.clone(),
                    segment: label.id,
                    xyz: [x, y, z],
                });
                let Some(objects) = objects else {
                    let status_url =
                        label_review_item_url(&item_origin, &item_dataset, &label_name, label.id);
                    let toggled = get_json::<serde_json::Value>(&status_url)
                        .await
                        .ok()
                        .and_then(|value| value.get("toggled").and_then(|value| value.as_bool()))
                        .unwrap_or(true);
                    self.measurements
                        .object_context_menu
                        .set(Some(ObjectContextMenu {
                            client,
                            object_name: label_name,
                            id: label.id,
                            toggled,
                            centroid: [x as f64, y as f64, z as f64],
                            label_only: true,
                            proof: proof.clone(),
                        }));
                    return;
                };
                let url = object_item_url(&item_origin, &item_dataset, &objects, label.id);
                match get_json::<serde_json::Value>(&url).await {
                    Ok(item) => {
                        let centroid = [
                            item.get("x")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(x as f64),
                            item.get("y")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(y as f64),
                            item.get("z")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(z as f64),
                        ];
                        let toggled = item
                            .get("toggled")
                            .and_then(|value| value.as_bool())
                            .unwrap_or(true);
                        self.measurements
                            .object_context_menu
                            .set(Some(ObjectContextMenu {
                                client,
                                object_name: objects.clone(),
                                id: label.id,
                                toggled,
                                centroid,
                                label_only: false,
                                proof: proof.clone(),
                            }));
                        self.store_selected_object(&objects, item);
                    }
                    Err(message) => self.fail(format!("label object inspection: {message}")),
                }
            });
        }
    }

    pub(super) fn clear_hovered_labels(self) {
        self.features
            .label_hover_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.features.hovered_labels.set(Vec::new());
        self.features.hovered_label_position.set(None);
    }

    pub(super) fn count_regions(self, label: String, objects: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let url = regions_url(&origin, &dataset, &label, &objects);
        spawn_local(async move {
            match get_json::<Vec<RegionCount>>(&url).await {
                Ok(rows) => self.features.region_counts.set(rows),
                Err(message) => self.fail(format!("region counts: {message}")),
            }
        })
    }
}
