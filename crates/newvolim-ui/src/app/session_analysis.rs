// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn show_analysis(self) {
        self.route.page.set(WorkspacePage::Analysis);
        let selected = self
            .analysis
            .selected_collection
            .get_untracked()
            .map(|collection| collection.id.0);
        update_workspace_url(WorkspacePage::Analysis, selected.as_deref(), None);
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<Vec<CollectionSummary>>(&collections_url(&origin)).await {
                Ok(collections) => self.analysis.collections.set(collections),
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn begin_analysis_request(self, key: AnalysisQueryKey) -> RequestToken {
        self.analysis
            .requests
            .try_update_value(|store| store.request(key))
            .expect("analysis request store is live")
    }

    pub(super) fn accepts_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
    ) -> bool {
        self.analysis
            .requests
            .try_with_value(|store| store.accepts(token, key))
            .unwrap_or(false)
    }

    pub(super) fn finish_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
    ) -> bool {
        self.analysis
            .requests
            .try_update_value(|store| store.finish(token, key))
            .unwrap_or(false)
    }

    pub(super) fn fail_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
        message: String,
    ) -> bool {
        let accepted = self
            .analysis
            .requests
            .try_update_value(|store| store.fail(token, key, message.clone()))
            .unwrap_or(false);
        if accepted {
            self.fail(message);
        }
        accepted
    }

    pub(super) fn open_collection(self, id: String) {
        self.route.page.set(WorkspacePage::Analysis);
        update_workspace_url(WorkspacePage::Analysis, Some(&id), None);
        self.status.set(format!("Opening analysis {id}…"));
        self.analysis.embedding.set(None);
        self.analysis.selected_object.set(None);
        self.analysis.located_object.set(None);
        self.analysis.selected_objects.set(Vec::new());
        self.analysis.predicates.set(Vec::new());
        self.analysis.histogram.set(None);
        self.analysis.grouped_histogram.set(None);
        self.analysis.histogram_column.set(None);
        self.analysis.color_column.set(None);
        self.analysis.pending_selection.set_value(Vec::new());
        self.analysis.embedding_axes.set(Vec::new());
        self.analysis.embedding_3d.set(false);
        self.analysis.embedding_camera.set([0.65, -0.45, 1.0]);
        self.analysis.scree_open.set(false);
        if let Some(cache) = load_analysis_workspace_cache(&id) {
            self.analysis.predicates.set(cache.predicates);
            self.analysis.color_column.set(cache.color_column);
            self.analysis.histogram_column.set(cache.histogram_column);
            self.analysis
                .pending_selection
                .set_value(cache.selected_objects);
            self.analysis.embedding_axes.set(cache.axes);
            self.analysis.embedding_3d.set(cache.view_3d);
        }
        self.analysis.embedding_loading.set(true);
        let origin = self.origin.get_untracked();
        let request_key = AnalysisQueryKey::collection(origin.clone(), CollectionId(id.clone()));
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            match get_json::<CollectionManifest>(&collection_url(&origin, &id)).await {
                Ok(manifest) => {
                    if !self.accepts_analysis_request(request_token, &request_key) {
                        return;
                    }
                    self.status
                        .set(format!("{} observations", manifest.observation_count));
                    let embedding = manifest.embeddings.first().map(|item| item.id.0.clone());
                    let first_measurement = manifest
                        .columns
                        .iter()
                        .find(|column| column.role == CollectionColumnRole::Measurement)
                        .map(|column| column.name.clone());
                    if self.analysis.histogram_column.get_untracked().is_none() {
                        self.analysis
                            .histogram_column
                            .set(first_measurement.clone());
                    }
                    let stored_axes = manifest
                        .embeddings
                        .first()
                        .map(|embedding| embedding.coordinate_columns.clone())
                        .unwrap_or_default();
                    let mut axes = self.analysis.embedding_axes.get_untracked();
                    let wanted = if self.analysis.embedding_3d.get_untracked() {
                        3
                    } else {
                        2
                    };
                    if axes.len() != wanted
                        || axes.iter().any(|axis| !stored_axes.contains(axis))
                        || axes.iter().collect::<HashSet<_>>().len() != axes.len()
                    {
                        axes = stored_axes.iter().take(wanted).cloned().collect();
                    }
                    if axes.len() < 3 {
                        self.analysis.embedding_3d.set(false);
                    }
                    self.analysis.embedding_axes.set(axes.clone());
                    self.analysis.selected_collection.set(Some(manifest));
                    if let Some(embedding) = embedding {
                        let request = CollectionEmbeddingQuery {
                            embedding_id: EmbeddingId(embedding),
                            limit: 100_000,
                            predicates: self.analysis.predicates.get_untracked(),
                            color_column: self.analysis.color_column.get_untracked(),
                            axes,
                        };
                        let embedding_key = AnalysisQueryKey::embedding(
                            origin.clone(),
                            CollectionId(id.clone()),
                            &request,
                        );
                        let embedding_token = self.begin_analysis_request(embedding_key.clone());
                        match post_json::<EmbeddingSample, _>(
                            &collection_embedding_query_url(&origin, &id),
                            &request,
                        )
                        .await
                        {
                            Ok(sample) => {
                                if !self.finish_analysis_request(embedding_token, &embedding_key) {
                                    return;
                                }
                                let pending = self.analysis.pending_selection.get_value();
                                let selected = sample
                                    .points
                                    .iter()
                                    .filter(|point| pending.contains(&point.object))
                                    .cloned()
                                    .collect::<Vec<_>>();
                                self.analysis.selected_object.set(selected.last().cloned());
                                self.analysis.selected_objects.set(selected);
                                self.analysis.embedding.set(Some(Arc::new(sample)));
                            }
                            Err(message) => {
                                if self.fail_analysis_request(
                                    embedding_token,
                                    &embedding_key,
                                    message,
                                ) {
                                    self.analysis.embedding_loading.set(false);
                                }
                                return;
                            }
                        }
                    }
                    if let Some(column) = self
                        .analysis
                        .histogram_column
                        .get_untracked()
                        .or(first_measurement)
                    {
                        self.load_analysis_histogram(column);
                    }
                }
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message) {
                        self.analysis.embedding_loading.set(false);
                    }
                    return;
                }
            }
            if self.finish_analysis_request(request_token, &request_key) {
                self.analysis.embedding_loading.set(false);
            }
        });
    }

    pub(super) fn refresh_analysis_query(self) {
        let Some(collection) = self.analysis.selected_collection.get_untracked() else {
            return;
        };
        let Some(embedding) = collection.embeddings.first() else {
            return;
        };
        let request = CollectionEmbeddingQuery {
            embedding_id: embedding.id.clone(),
            limit: 100_000,
            predicates: self.analysis.predicates.get_untracked(),
            color_column: self.analysis.color_column.get_untracked(),
            axes: self.analysis.embedding_axes.get_untracked(),
        };
        let origin = self.origin.get_untracked();
        let url = collection_embedding_query_url(&origin, &collection.id.0);
        let request_key = AnalysisQueryKey::embedding(origin, collection.id.clone(), &request);
        let request_token = self.begin_analysis_request(request_key.clone());
        self.analysis.embedding_loading.set(true);
        spawn_local(async move {
            match post_json::<EmbeddingSample, _>(&url, &request).await {
                Ok(sample) => {
                    if !self.accepts_analysis_request(request_token, &request_key) {
                        return;
                    }
                    let selected_objects = self
                        .analysis
                        .selected_objects
                        .get_untracked()
                        .into_iter()
                        .map(|point| point.object)
                        .collect::<HashSet<_>>();
                    let selected = sample
                        .points
                        .iter()
                        .filter(|point| selected_objects.contains(&point.object))
                        .cloned()
                        .collect::<Vec<_>>();
                    self.analysis.selected_object.set(selected.last().cloned());
                    self.analysis.selected_objects.set(selected);
                    self.analysis.embedding.set(Some(Arc::new(sample)));
                }
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message) {
                        self.analysis.embedding_loading.set(false);
                    }
                    return;
                }
            }
            if self.finish_analysis_request(request_token, &request_key) {
                self.analysis.embedding_loading.set(false);
            }
        });
    }

    pub(super) fn set_analysis_projection(
        self,
        view_3d: bool,
        axis_index: Option<usize>,
        axis: Option<String>,
    ) {
        let Some(collection) = self.analysis.selected_collection.get_untracked() else {
            return;
        };
        let Some(embedding) = collection.embeddings.first() else {
            return;
        };
        let wanted = if view_3d && embedding.coordinate_columns.len() >= 3 {
            3
        } else {
            2
        };
        let mut axes = self.analysis.embedding_axes.get_untracked();
        while axes.len() < wanted {
            if let Some(next) = embedding
                .coordinate_columns
                .iter()
                .find(|column| !axes.contains(column))
            {
                axes.push(next.clone());
            } else {
                break;
            }
        }
        axes.truncate(wanted);
        if let (Some(index), Some(axis)) = (axis_index, axis) {
            if index < axes.len()
                && embedding.coordinate_columns.contains(&axis)
                && !axes
                    .iter()
                    .enumerate()
                    .any(|(other, selected)| other != index && selected == &axis)
            {
                axes[index] = axis;
            }
        }
        self.analysis.embedding_3d.set(wanted == 3);
        self.analysis.embedding_axes.set(axes);
        self.analysis.embedding_camera.set([0.65, -0.45, 1.0]);
        self.refresh_analysis_query();
        self.save_analysis_workspace();
    }

    pub(super) fn refresh_analysis_metadata(self) {
        let Some(collection) = self.analysis.selected_collection.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let id = collection.id.0.clone();
        let url = collection_refresh_metadata_url(&origin, &id);
        let request_key = AnalysisQueryKey::metadata(origin, collection.id);
        let request_token = self.begin_analysis_request(request_key.clone());
        self.status.set("Refreshing image metadata…".into());
        spawn_local(async move {
            match post_json::<CollectionManifest, _>(&url, &serde_json::json!({})).await {
                Ok(manifest) => {
                    if !self.finish_analysis_request(request_token, &request_key) {
                        return;
                    }
                    self.analysis.selected_collection.set(Some(manifest));
                    self.status.set("Image metadata refreshed".into());
                    self.refresh_analysis_query();
                }
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message);
                }
            }
        });
    }

    pub(super) fn load_analysis_histogram(self, column: String) {
        let Some(collection) = self.analysis.selected_collection.get_untracked() else {
            return;
        };
        self.analysis.histogram_column.set(Some(column.clone()));
        self.refresh_analysis_split_histograms();
        let histogram_column = column.clone();
        let request = CollectionHistogramRequest {
            column,
            bins: 64,
            predicates: self
                .analysis
                .predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != histogram_column)
                .collect(),
            group_by: None,
        };
        let origin = self.origin.get_untracked();
        let url = collection_histogram_query_url(&origin, &collection.id.0);
        let request_key = AnalysisQueryKey::histogram(origin, collection.id.clone(), &request);
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            match post_json::<CollectionHistogram, _>(&url, &request).await {
                Ok(histogram) if self.finish_analysis_request(request_token, &request_key) => {
                    self.analysis.histogram.set(Some(histogram))
                }
                Ok(_) => {}
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message);
                }
            }
        });
    }

    /// The color column, when it is categorical with few enough categories to split by.
    pub(super) fn analysis_split_color_column(self) -> Option<newvolim_protocol::CollectionColumn> {
        let selected = self.analysis.color_column.get();
        self.analysis
            .selected_collection
            .get()?
            .columns
            .into_iter()
            .find(|column| {
                Some(column.name.as_str()) == selected.as_deref()
                    && matches!(
                        column.data_type,
                        CollectionColumnType::Categorical | CollectionColumnType::Boolean
                    )
                    && (2..=12).contains(&column.categories.len())
            })
    }

    /// Reload the split histograms after the measure, color or gates change, or drop them while
    /// splitting is off or the color cannot be split by.
    pub(super) fn refresh_analysis_split_histograms(self) {
        if self.analysis.histogram_mode.get_untracked().is_split()
            && untrack(|| self.analysis_split_color_column()).is_some()
        {
            self.load_analysis_grouped_histogram();
        } else {
            self.analysis.grouped_histogram.set(None);
        }
    }

    pub(super) fn load_analysis_grouped_histogram(self) {
        let (Some(collection), Some(column), Some(group_by)) = (
            self.analysis.selected_collection.get_untracked(),
            self.analysis.histogram_column.get_untracked(),
            self.analysis.color_column.get_untracked(),
        ) else {
            return;
        };
        let request = CollectionHistogramRequest {
            column: column.clone(),
            bins: 64,
            predicates: self
                .analysis
                .predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != column)
                .collect(),
            group_by: Some(group_by),
        };
        let origin = self.origin.get_untracked();
        let url = collection_histogram_query_url(&origin, &collection.id.0);
        let request_key = AnalysisQueryKey::histogram(origin, collection.id.clone(), &request);
        let request_token = self.begin_analysis_request(request_key.clone());
        self.analysis.grouped_histogram_loading.set(true);
        self.analysis.grouped_histogram.set(None);
        spawn_local(async move {
            match post_json::<CollectionHistogram, _>(&url, &request).await {
                Ok(histogram) if self.finish_analysis_request(request_token, &request_key) => {
                    self.analysis.grouped_histogram.set(Some(histogram))
                }
                Ok(_) => return,
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message) {
                        self.analysis.grouped_histogram_loading.set(false);
                    }
                    return;
                }
            }
            if self.accepts_analysis_request(request_token, &request_key) {
                self.analysis.grouped_histogram_loading.set(false);
            }
        });
    }

    pub(super) fn clear_label_selection(self) {
        self.features.label_layers.update(|layers| {
            for layer in layers {
                layer.selected = None;
                layer.additional_selected.clear();
                layer.isolate = false;
                layer.merge_pick = None;
            }
        });
        self.measurements.proofread.update(|state| {
            state.selected = None;
            state.selected_fragments = None;
        });
        self.measurements
            .feature_generation
            .update(|value| *value = value.wrapping_add(1));
        self.measurements.object_marker_cache.set_value(None);
        self.request_volume();
    }

    pub(super) fn set_analysis_range(self, column: String, range: Option<[f64; 2]>) {
        self.analysis.predicates.update(|predicates| {
            predicates.retain(|predicate| predicate.column != column);
            if let Some([minimum, maximum]) = range.filter(|range| range[0] <= range[1]) {
                predicates.push(CollectionRangePredicate {
                    column: column.clone(),
                    minimum,
                    maximum,
                });
            }
        });
        self.refresh_analysis_query();
        self.load_analysis_histogram(column);
        self.save_analysis_workspace();
    }

    pub(super) fn set_analysis_embedding_rectangle(
        self,
        x_column: String,
        y_column: String,
        x_range: [f64; 2],
        y_range: [f64; 2],
        additive: bool,
    ) {
        self.analysis.predicates.update(|predicates| {
            if !additive {
                predicates.clear();
            }
            predicates
                .retain(|predicate| predicate.column != x_column && predicate.column != y_column);
            predicates.push(CollectionRangePredicate {
                column: x_column,
                minimum: x_range[0].min(x_range[1]),
                maximum: x_range[0].max(x_range[1]),
            });
            predicates.push(CollectionRangePredicate {
                column: y_column,
                minimum: y_range[0].min(y_range[1]),
                maximum: y_range[0].max(y_range[1]),
            });
        });
        self.refresh_analysis_query();
        if let Some(column) = self.analysis.histogram_column.get_untracked() {
            self.load_analysis_histogram(column);
        }
        self.save_analysis_workspace();
    }

    pub(super) fn select_analysis_point(self, point: EmbeddingPoint, additive: bool) {
        if additive {
            self.analysis.selected_objects.update(|selected| {
                if let Some(index) = selected
                    .iter()
                    .position(|candidate| candidate.object == point.object)
                {
                    selected.remove(index);
                } else {
                    selected.push(point.clone());
                }
            });
        } else {
            self.analysis.selected_objects.set(vec![point.clone()]);
        }
        let primary = self
            .analysis
            .selected_objects
            .get_untracked()
            .last()
            .cloned();
        self.analysis.selected_object.set(primary.clone());
        self.analysis.located_object.set(None);
        self.save_analysis_workspace();
        let (Some(primary), Some(collection)) =
            (primary, self.analysis.selected_collection.get_untracked())
        else {
            return;
        };
        let origin = self.origin.get_untracked();
        let url = collection_object_lookup_url(&origin, &collection.id.0);
        let request = ObservationLookupRequest {
            objects: vec![primary.object],
        };
        let request_key = AnalysisQueryKey::object_lookup(origin, collection.id.clone(), &request);
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            match post_json::<Vec<LocatedObject>, _>(&url, &request).await {
                Ok(located) if self.finish_analysis_request(request_token, &request_key) => {
                    self.analysis.located_object.set(located.into_iter().next());
                }
                Ok(_) => {}
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message);
                }
            }
        });
    }

    pub(super) fn save_analysis_workspace(self) {
        let Some(collection) = self.analysis.selected_collection.get_untracked() else {
            return;
        };
        let cache = AnalysisWorkspaceCache {
            version: ANALYSIS_WORKSPACE_CACHE_VERSION,
            collection_id: collection.id.0.clone(),
            predicates: self.analysis.predicates.get_untracked(),
            color_column: self.analysis.color_column.get_untracked(),
            histogram_column: self.analysis.histogram_column.get_untracked(),
            selected_objects: self
                .analysis
                .selected_objects
                .get_untracked()
                .into_iter()
                .map(|point| point.object)
                .collect(),
            axes: self.analysis.embedding_axes.get_untracked(),
            view_3d: self.analysis.embedding_3d.get_untracked(),
        };
        if let (Ok(Some(storage)), Ok(value)) =
            (window().local_storage(), serde_json::to_string(&cache))
        {
            let _ = storage.set_item(&analysis_workspace_cache_key(&cache.collection_id), &value);
        }
    }
}
