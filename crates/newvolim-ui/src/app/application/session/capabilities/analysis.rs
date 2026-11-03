//! Analysis feature operations.
use super::AnalysisActions;
use crate::app::core::route_store::RouteCommand;
use crate::app::services::http_client::{
    get_route, post_route, post_route_bytes, RouteClientError,
};
use crate::lifecycle::RequestToken;
use crate::request_store::{AnalysisConnectionAuthority, AnalysisQueryKey};
use crate::workspace_route::{update_workspace_url, WorkspacePage};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    CollectionColumnRole, CollectionColumnType, CollectionEmbeddingQuery,
    CollectionHistogramRequest, CollectionId, CollectionRangePredicate, EmbeddingId,
    EmbeddingPoint, ObservationLookupRequest,
};
use std::{collections::HashSet, sync::Arc};

const ANALYSIS_WORKSPACE_CACHE_VERSION: u32 = 1;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnalysisWorkspaceCache {
    version: u32,
    collection_id: String,
    #[serde(default)]
    predicates: Vec<CollectionRangePredicate>,
    #[serde(default)]
    color_column: Option<String>,
    #[serde(default)]
    histogram_column: Option<String>,
    #[serde(default)]
    selected_objects: Vec<newvolim_protocol::ObjectRef>,
    #[serde(default)]
    axes: Vec<String>,
    #[serde(default)]
    view_3d: bool,
}

fn analysis_workspace_cache_key(collection_id: &str) -> String {
    format!("rozt.analysisWorkspace.v{ANALYSIS_WORKSPACE_CACHE_VERSION}.{collection_id}")
}

fn load_analysis_workspace_cache(collection_id: &str) -> Option<AnalysisWorkspaceCache> {
    let value = window()
        .local_storage()
        .ok()
        .flatten()?
        .get_item(&analysis_workspace_cache_key(collection_id))
        .ok()
        .flatten()?;
    serde_json::from_str::<AnalysisWorkspaceCache>(&value)
        .ok()
        .filter(|cache| {
            cache.version == ANALYSIS_WORKSPACE_CACHE_VERSION
                && cache.collection_id == collection_id
        })
}

#[cfg(feature = "ui-page-analysis")]
impl AnalysisActions {
    fn analysis_connection_authority(self) -> AnalysisConnectionAuthority {
        AnalysisConnectionAuthority {
            origin: self.analysis.origin.get_untracked(),
            generation: self.analysis.requests.connection_generation(),
        }
    }
    pub(in crate::app) fn show_analysis(self) {
        self.analysis
            .route
            .apply(RouteCommand::PageOpened(WorkspacePage::Analysis));
        let selected = self
            .analysis
            .store
            .selected_collection
            .get_untracked()
            .map(|collection| collection.id.0);
        update_workspace_url(WorkspacePage::Analysis, selected.as_deref(), None);
        let origin = self.analysis.origin.get_untracked();
        let connection_generation = self.analysis.requests.connection_generation();
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::CollectionsList,
            >(
                &origin,
                &newvolim_protocol::NoParameters {},
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(collections)
                    if self
                        .analysis
                        .accepts_connection(connection_generation, &origin) =>
                {
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::CollectionsLoaded(
                            collections,
                        ),
                    )
                }
                Err(message)
                    if self
                        .analysis
                        .accepts_connection(connection_generation, &origin) =>
                {
                    self.analysis.fail(message.to_string())
                }
                Ok(_) | Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn close_analysis_collection(self) {
        self.analysis.store.retire_requests();
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(false),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::DisplayCollection(None));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::DisplayEmbedding(None));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(None));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::ResolveLocatedObject(None),
        );
    }

    pub(in crate::app) fn begin_analysis_request(self, key: AnalysisQueryKey) -> RequestToken {
        self.analysis.store.begin_request(key)
    }

    pub(in crate::app) fn accepts_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
    ) -> bool {
        self.analysis.store.accepts_request(token, key)
    }

    pub(in crate::app) fn finish_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
    ) -> bool {
        self.analysis.store.finish_request(token, key)
    }

    pub(in crate::app) fn fail_analysis_request(
        self,
        token: RequestToken,
        key: &AnalysisQueryKey,
        message: String,
    ) -> bool {
        let accepted = self
            .analysis
            .store
            .fail_request(token, key, message.clone());
        if accepted {
            self.analysis.fail(message.to_string());
        }
        accepted
    }

    pub(in crate::app) fn open_collection(self, id: String) {
        self.analysis
            .route
            .apply(RouteCommand::PageOpened(WorkspacePage::Analysis));
        update_workspace_url(WorkspacePage::Analysis, Some(&id), None);
        self.analysis.set_status(format!("Opening analysis {id}…"));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::DisplayEmbedding(None));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(None));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::ResolveLocatedObject(None),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::CommitObjectSelection(
                Vec::new(),
            ));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::CommitGates(Vec::new()));
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::PresentHistogram(None));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::GroupedPresentHistogram(None),
        );
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::HistogramColumnChosen(None),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::ColorColumnChosen(None));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::RestorePendingSelection(
                Vec::new(),
            ),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::ChooseAxes(Vec::new()));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::ChooseProjectionMode(false),
        );
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MoveCamera([0.65, -0.45, 1.0]),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::ShowScree(false));
        if let Some(cache) = load_analysis_workspace_cache(&id) {
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::CommitGates(
                    cache.predicates,
                ),
            );
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::ColorColumnChosen(
                    cache.color_column,
                ),
            );
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::HistogramColumnChosen(
                    cache.histogram_column,
                ),
            );
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::RestorePendingSelection(
                    cache.selected_objects,
                ),
            );
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::ChooseAxes(cache.axes),
            );
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::ChooseProjectionMode(
                    cache.view_3d,
                ),
            );
        }
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(true),
        );
        let origin = self.analysis.origin.get_untracked();
        let request_key = AnalysisQueryKey::collection(
            self.analysis_connection_authority(),
            CollectionId(id.clone()),
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::CollectionsGet,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::CollectionPath { id: id.clone() },
                &newvolim_protocol::NoParameters {},
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(manifest) => {
                    if !self.accepts_analysis_request(request_token, &request_key) {
                        return;
                    }
                    self.analysis
                        .shell
                        .status(format!("{} observations", manifest.observation_count));
                    let embedding = manifest.embeddings.first().map(|item| item.id.0.clone());
                    let first_measurement = manifest
                        .columns
                        .iter()
                        .find(|column| column.role == CollectionColumnRole::Measurement)
                        .map(|column| column.name.clone());
                    if self
                        .analysis
                        .store
                        .histogram_column
                        .get_untracked()
                        .is_none()
                    {
                        self.analysis.store.apply(
                            crate::app::services::analysis_store::AnalysisCommand::HistogramColumnChosen(
                                first_measurement.clone(),
                            ),
                        );
                    }
                    let stored_axes = manifest
                        .embeddings
                        .first()
                        .map(|embedding| embedding.coordinate_columns.clone())
                        .unwrap_or_default();
                    let mut axes = self.analysis.store.embedding_axes.get_untracked();
                    let wanted = if self.analysis.store.embedding_3d.get_untracked() {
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
                        self.analysis
                            .store
                            .apply(crate::app::services::analysis_store::AnalysisCommand::ChooseProjectionMode(false));
                    }
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::ChooseAxes(
                            axes.clone(),
                        ),
                    );
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayCollection(
                            Some(manifest),
                        ),
                    );
                    if let Some(embedding) = embedding {
                        let request = CollectionEmbeddingQuery {
                            embedding_id: EmbeddingId(embedding),
                            limit: 100_000,
                            predicates: self.analysis.store.predicates.get_untracked(),
                            color_column: self.analysis.store.color_column.get_untracked(),
                            axes,
                        };
                        let embedding_key = AnalysisQueryKey::embedding(
                            self.analysis_connection_authority(),
                            CollectionId(id.clone()),
                            &request,
                        );
                        let embedding_token = self.begin_analysis_request(embedding_key.clone());
                        let target = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::CollectionsQueryEmbeddingColumnar,
                        >(
                            &origin,
                            &newvolim_api_contracts::endpoints::CollectionPath { id: id.clone() },
                            &newvolim_protocol::NoParameters {},
                        );
                        match match target {
                            Ok(target) => {
                                post_route_bytes(&target, &request).await.and_then(|bytes| {
                                    newvolim_protocol::decode_embedding_sample_columnar(&bytes)
                                        .map_err(RouteClientError::Contract)
                                })
                            }
                            Err(error) => Err(error.into()),
                        } {
                            Ok(sample) => {
                                if !self.finish_analysis_request(embedding_token, &embedding_key) {
                                    return;
                                }
                                let pending = self.analysis.store.pending_selection();
                                let selected = sample
                                    .points
                                    .iter()
                                    .filter(|point| pending.contains(&point.object))
                                    .cloned()
                                    .collect::<Vec<_>>();
                                self.analysis.store.apply(
                                    crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(
                                        selected.last().cloned(),
                                    ),
                                );
                                self.analysis.store.apply(
                                    crate::app::services::analysis_store::AnalysisCommand::CommitObjectSelection(selected),
                                );
                                self.analysis.store.apply(
                                    crate::app::services::analysis_store::AnalysisCommand::DisplayEmbedding(Some(Arc::new(
                                        sample,
                                    ))),
                                );
                            }
                            Err(message) => {
                                if self.fail_analysis_request(
                                    embedding_token,
                                    &embedding_key,
                                    message.to_string(),
                                ) {
                                    self.analysis.store.apply(
                                        crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(false),
                                    );
                                }
                                return;
                            }
                        }
                    }
                    if let Some(column) = self
                        .analysis
                        .store
                        .histogram_column
                        .get_untracked()
                        .or(first_measurement)
                    {
                        self.load_analysis_histogram(column);
                    }
                }
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message.to_string())
                    {
                        self.analysis
                            .store
                            .apply(crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(false));
                    }
                    return;
                }
            }
            if self.finish_analysis_request(request_token, &request_key) {
                self.analysis.store.apply(
                    crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(
                        false,
                    ),
                );
            }
        });
    }

    pub(in crate::app) fn refresh_analysis_query(self) {
        let Some(collection) = self.analysis.store.selected_collection.get_untracked() else {
            return;
        };
        let Some(embedding) = collection.embeddings.first() else {
            return;
        };
        let request = CollectionEmbeddingQuery {
            embedding_id: embedding.id.clone(),
            limit: 100_000,
            predicates: self.analysis.store.predicates.get_untracked(),
            color_column: self.analysis.store.color_column.get_untracked(),
            axes: self.analysis.store.embedding_axes.get_untracked(),
        };
        let origin = self.analysis.origin.get_untracked();
        let request_key = AnalysisQueryKey::embedding(
            self.analysis_connection_authority(),
            collection.id.clone(),
            &request,
        );
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CollectionsQueryEmbeddingColumnar,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CollectionPath {
                id: collection.id.0.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(true),
        );
        spawn_local(async move {
            match match target {
                Ok(target) => post_route_bytes(&target, &request).await.and_then(|bytes| {
                    newvolim_protocol::decode_embedding_sample_columnar(&bytes)
                        .map_err(RouteClientError::Contract)
                }),
                Err(error) => Err(error.into()),
            } {
                Ok(sample) => {
                    if !self.accepts_analysis_request(request_token, &request_key) {
                        return;
                    }
                    let selected_objects = self
                        .analysis
                        .store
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
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(
                            selected.last().cloned(),
                        ),
                    );
                    self.analysis
                        .store
                        .apply(crate::app::services::analysis_store::AnalysisCommand::CommitObjectSelection(selected));
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayEmbedding(
                            Some(Arc::new(sample)),
                        ),
                    );
                }
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message.to_string())
                    {
                        self.analysis
                            .store
                            .apply(crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(false));
                    }
                    return;
                }
            }
            if self.finish_analysis_request(request_token, &request_key) {
                self.analysis.store.apply(
                    crate::app::services::analysis_store::AnalysisCommand::MarkEmbeddingLoading(
                        false,
                    ),
                );
            }
        });
    }

    pub(in crate::app) fn set_analysis_projection(
        self,
        view_3d: bool,
        axis_index: Option<usize>,
        axis: Option<String>,
    ) {
        let Some(collection) = self.analysis.store.selected_collection.get_untracked() else {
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
        let mut axes = self.analysis.store.embedding_axes.get_untracked();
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
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::ChooseProjectionMode(
                wanted == 3,
            ),
        );
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::ChooseAxes(axes));
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MoveCamera([0.65, -0.45, 1.0]),
        );
        self.refresh_analysis_query();
        self.save_analysis_workspace();
    }

    pub(in crate::app) fn refresh_analysis_metadata(self) {
        let Some(collection) = self.analysis.store.selected_collection.get_untracked() else {
            return;
        };
        let origin = self.analysis.origin.get_untracked();
        let id = collection.id.0.clone();
        let request_key =
            AnalysisQueryKey::metadata(self.analysis_connection_authority(), collection.id);
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CollectionsRefreshMetadata,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CollectionPath { id },
            &newvolim_protocol::NoParameters {},
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        self.analysis.set_status("Refreshing image metadata…");
        spawn_local(async move {
            match match target {
                Ok(target) => post_route(&target, &()).await,
                Err(error) => Err(error.into()),
            } {
                Ok(manifest) => {
                    if !self.finish_analysis_request(request_token, &request_key) {
                        return;
                    }
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::DisplayCollection(
                            Some(manifest),
                        ),
                    );
                    self.analysis.set_status("Image metadata refreshed");
                    self.refresh_analysis_query();
                }
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message.to_string());
                }
            }
        });
    }

    pub(in crate::app) fn load_analysis_histogram(self, column: String) {
        let Some(collection) = self.analysis.store.selected_collection.get_untracked() else {
            return;
        };
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::HistogramColumnChosen(Some(
                column.clone(),
            )),
        );
        self.refresh_analysis_split_histograms();
        let histogram_column = column.clone();
        let request = CollectionHistogramRequest {
            column,
            bins: 64,
            predicates: self
                .analysis
                .store
                .predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != histogram_column)
                .collect(),
            group_by: None,
        };
        let origin = self.analysis.origin.get_untracked();
        let request_key = AnalysisQueryKey::histogram(
            self.analysis_connection_authority(),
            collection.id.clone(),
            &request,
        );
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CollectionsQueryHistogram,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CollectionPath {
                id: collection.id.0.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(histogram) if self.finish_analysis_request(request_token, &request_key) => {
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::PresentHistogram(
                            Some(histogram),
                        ),
                    )
                }
                Ok(_) => {}
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message.to_string());
                }
            }
        });
    }

    /// The color column, when it is categorical with few enough categories to split by.
    pub(in crate::app) fn analysis_split_color_column(
        self,
    ) -> Option<newvolim_protocol::CollectionColumn> {
        let selected = self.analysis.store.color_column.get();
        self.analysis
            .store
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
    pub(in crate::app) fn refresh_analysis_split_histograms(self) {
        if self
            .analysis
            .store
            .histogram_mode
            .get_untracked()
            .is_split()
            && untrack(|| self.analysis_split_color_column()).is_some()
        {
            self.load_analysis_grouped_histogram();
        } else {
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::GroupedPresentHistogram(
                    None,
                ),
            );
        }
    }

    pub(in crate::app) fn load_analysis_grouped_histogram(self) {
        let (Some(collection), Some(column), Some(group_by)) = (
            self.analysis.store.selected_collection.get_untracked(),
            self.analysis.store.histogram_column.get_untracked(),
            self.analysis.store.color_column.get_untracked(),
        ) else {
            return;
        };
        let request = CollectionHistogramRequest {
            column: column.clone(),
            bins: 64,
            predicates: self
                .analysis
                .store
                .predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != column)
                .collect(),
            group_by: Some(group_by),
        };
        let origin = self.analysis.origin.get_untracked();
        let request_key = AnalysisQueryKey::histogram(
            self.analysis_connection_authority(),
            collection.id.clone(),
            &request,
        );
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CollectionsQueryHistogram,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CollectionPath {
                id: collection.id.0.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::MarkGroupedHistogramLoading(
                true,
            ),
        );
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::GroupedPresentHistogram(None),
        );
        spawn_local(async move {
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(histogram) if self.finish_analysis_request(request_token, &request_key) => self
                    .analysis
                    .store
                    .apply(crate::app::services::analysis_store::AnalysisCommand::GroupedPresentHistogram(Some(
                        histogram,
                    ))),
                Ok(_) => return,
                Err(message) => {
                    if self.fail_analysis_request(request_token, &request_key, message.to_string())
                    {
                        self.analysis.store.apply(
                            crate::app::services::analysis_store::AnalysisCommand::MarkGroupedHistogramLoading(false),
                        );
                    }
                    return;
                }
            }
            if self.accepts_analysis_request(request_token, &request_key) {
                self.analysis.store.apply(
                    crate::app::services::analysis_store::AnalysisCommand::MarkGroupedHistogramLoading(false),
                );
            }
        });
    }

    pub(in crate::app) fn set_analysis_range(self, column: String, range: Option<[f64; 2]>) {
        let mut predicates = self.analysis.store.predicates.get_untracked();
        predicates.retain(|predicate| predicate.column != column);
        if let Some([minimum, maximum]) = range.filter(|range| range[0] <= range[1]) {
            predicates.push(CollectionRangePredicate {
                column: column.clone(),
                minimum,
                maximum,
            });
        }
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::CommitGates(predicates));
        self.refresh_analysis_query();
        self.load_analysis_histogram(column);
        self.save_analysis_workspace();
    }

    pub(in crate::app) fn set_analysis_embedding_rectangle(
        self,
        x_column: String,
        y_column: String,
        x_range: [f64; 2],
        y_range: [f64; 2],
        additive: bool,
    ) {
        let mut predicates = self.analysis.store.predicates.get_untracked();
        if !additive {
            predicates.clear();
        }
        predicates.retain(|predicate| predicate.column != x_column && predicate.column != y_column);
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
        self.analysis
            .store
            .apply(crate::app::services::analysis_store::AnalysisCommand::CommitGates(predicates));
        self.refresh_analysis_query();
        if let Some(column) = self.analysis.store.histogram_column.get_untracked() {
            self.load_analysis_histogram(column);
        }
        self.save_analysis_workspace();
    }

    pub(in crate::app) fn select_analysis_point(self, point: EmbeddingPoint, additive: bool) {
        if additive {
            let mut selected = self.analysis.store.selected_objects.get_untracked();
            if let Some(index) = selected
                .iter()
                .position(|candidate| candidate.object == point.object)
            {
                selected.remove(index);
            } else {
                selected.push(point.clone());
            }
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::CommitObjectSelection(
                    selected,
                ),
            );
        } else {
            self.analysis.store.apply(
                crate::app::services::analysis_store::AnalysisCommand::CommitObjectSelection(vec![
                    point.clone(),
                ]),
            );
        }
        let primary = self
            .analysis
            .store
            .selected_objects
            .get_untracked()
            .last()
            .cloned();
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::FocusPrimaryObject(
                primary.clone(),
            ),
        );
        self.analysis.store.apply(
            crate::app::services::analysis_store::AnalysisCommand::ResolveLocatedObject(None),
        );
        self.save_analysis_workspace();
        let (Some(primary), Some(collection)) = (
            primary,
            self.analysis.store.selected_collection.get_untracked(),
        ) else {
            return;
        };
        let origin = self.analysis.origin.get_untracked();
        let request = ObservationLookupRequest {
            objects: vec![primary.object],
        };
        let request_key = AnalysisQueryKey::object_lookup(
            self.analysis_connection_authority(),
            collection.id.clone(),
            &request,
        );
        let target = crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::CollectionsLookupObjects,
        >(
            &origin,
            &newvolim_api_contracts::endpoints::CollectionPath {
                id: collection.id.0.clone(),
            },
            &newvolim_protocol::NoParameters {},
        );
        let request_token = self.begin_analysis_request(request_key.clone());
        spawn_local(async move {
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(located) if self.finish_analysis_request(request_token, &request_key) => {
                    self.analysis.store.apply(
                        crate::app::services::analysis_store::AnalysisCommand::ResolveLocatedObject(
                            located.into_iter().next(),
                        ),
                    );
                }
                Ok(_) => {}
                Err(message) => {
                    self.fail_analysis_request(request_token, &request_key, message.to_string());
                }
            }
        });
    }

    pub(in crate::app) fn save_analysis_workspace(self) {
        let Some(collection) = self.analysis.store.selected_collection.get_untracked() else {
            return;
        };
        let cache = AnalysisWorkspaceCache {
            version: ANALYSIS_WORKSPACE_CACHE_VERSION,
            collection_id: collection.id.0.clone(),
            predicates: self.analysis.store.predicates.get_untracked(),
            color_column: self.analysis.store.color_column.get_untracked(),
            histogram_column: self.analysis.store.histogram_column.get_untracked(),
            selected_objects: self
                .analysis
                .store
                .selected_objects
                .get_untracked()
                .into_iter()
                .map(|point| point.object)
                .collect(),
            axes: self.analysis.store.embedding_axes.get_untracked(),
            view_3d: self.analysis.store.embedding_3d.get_untracked(),
        };
        if let (Ok(Some(storage)), Ok(value)) =
            (window().local_storage(), serde_json::to_string(&cache))
        {
            let _ = storage.set_item(&analysis_workspace_cache_key(&cache.collection_id), &value);
        }
    }
}

#[cfg(not(feature = "ui-page-analysis"))]
impl AnalysisActions {
    pub(in crate::app) fn show_analysis(self) {
        self.analysis
            .route
            .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                WorkspacePage::Analysis,
            ));
        update_workspace_url(WorkspacePage::Analysis, None, None);
    }

    pub(in crate::app) fn open_collection(self, id: String) {
        self.analysis
            .route
            .apply(crate::app::core::route_store::RouteCommand::PageOpened(
                WorkspacePage::Analysis,
            ));
        update_workspace_url(WorkspacePage::Analysis, Some(&id), None);
    }
}

impl super::AnalysisController {
    fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.requests.accepts_connection(generation) && self.origin.get_untracked() == origin
    }

    fn set_status(self, message: impl Into<String>) {
        self.shell.status(message);
    }

    fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(&message));
        self.shell.error(Some(message));
    }
}
