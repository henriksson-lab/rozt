//! Authority-bound controller for the lineage panel's asynchronous projections.
//! Part of the tracking feature boundary.

use super::requests::WorkspaceRequestController;
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::feature_store::FeatureDomainStore;
use crate::app::services::feature_store::TrackingCommand;
use crate::app::services::http_client::{
    download_bytes, get_route, get_route_abortable, patch_route, post_route,
};
use crate::tracking_lineage::LineageMutationSnapshot;
use crate::tracking_state::SeriesState;
use crate::transport::core::route_target;
use crate::transport::tracking;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    FeatureSeries, LineageAnnotationOperation, LineageAnnotationSnapshot, TrackingOverviewQuery,
    TrackingSeriesBatchRequest,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct AnnotationRequestKey {
    dataset: String,
    objects: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FeatureRequestKey {
    dataset: String,
    objects: String,
    tracks: Vec<u64>,
    columns: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OverviewRequestKey {
    dataset: String,
    objects: String,
    min_branches: u32,
    bubbles: bool,
    bubble_frames: u32,
}

pub(in crate::app) enum TrackingPanelCommand {
    ClearAnnotations,
    LoadAnnotations {
        dataset: String,
        objects: String,
    },
    MutateAnnotation {
        dataset: String,
        objects: String,
        change: LineageAnnotationOperation,
    },
    LoadFeatures {
        dataset: String,
        objects: String,
        tracks: Vec<u64>,
        columns: Vec<String>,
    },
    ClearFeatures,
    LoadOverview {
        dataset: String,
        objects: String,
        query: TrackingOverviewQuery,
    },
    ClearOverview,
    ExportSeries {
        series: SeriesState,
    },
    Retire,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct TrackingPanelController {
    workspace_requests: WorkspaceRequestController,
    features: FeatureDomainStore,
    shell: SessionShellController,
    annotations_request: RequestAuthority<AnnotationRequestKey>,
    features_request: RequestAuthority<FeatureRequestKey>,
    overview_request: RequestAuthority<OverviewRequestKey>,
    annotations: RwSignal<LineageAnnotationSnapshot>,
    annotation_loading: RwSignal<bool>,
    annotation_saving: RwSignal<bool>,
    annotation_error: RwSignal<Option<String>>,
    feature_data: RwSignal<Vec<FeatureSeries>>,
    feature_loading: RwSignal<bool>,
    feature_error: RwSignal<Option<String>>,
    overview_loading: RwSignal<bool>,
    overview_error: RwSignal<Option<String>>,
}

impl TrackingPanelController {
    pub(in crate::app) fn new(
        workspace_requests: WorkspaceRequestController,
        features: FeatureDomainStore,
        shell: SessionShellController,
    ) -> Self {
        Self {
            workspace_requests,
            features,
            shell,
            annotations_request: RequestAuthority::new(),
            features_request: RequestAuthority::new(),
            overview_request: RequestAuthority::new(),
            annotations: RwSignal::new(LineageAnnotationSnapshot::default()),
            annotation_loading: RwSignal::new(false),
            annotation_saving: RwSignal::new(false),
            annotation_error: RwSignal::new(None),
            feature_data: RwSignal::new(Vec::new()),
            feature_loading: RwSignal::new(false),
            feature_error: RwSignal::new(None),
            overview_loading: RwSignal::new(false),
            overview_error: RwSignal::new(None),
        }
    }

    pub(in crate::app) fn annotations(self) -> ReadSignal<LineageAnnotationSnapshot> {
        self.annotations.read_only()
    }

    pub(in crate::app) fn annotation_loading(self) -> ReadSignal<bool> {
        self.annotation_loading.read_only()
    }

    pub(in crate::app) fn annotation_saving(self) -> ReadSignal<bool> {
        self.annotation_saving.read_only()
    }

    pub(in crate::app) fn annotation_error(self) -> ReadSignal<Option<String>> {
        self.annotation_error.read_only()
    }

    pub(in crate::app) fn feature_data(self) -> ReadSignal<Vec<FeatureSeries>> {
        self.feature_data.read_only()
    }

    pub(in crate::app) fn feature_loading(self) -> ReadSignal<bool> {
        self.feature_loading.read_only()
    }

    pub(in crate::app) fn feature_error(self) -> ReadSignal<Option<String>> {
        self.feature_error.read_only()
    }

    pub(in crate::app) fn overview_loading(self) -> ReadSignal<bool> {
        self.overview_loading.read_only()
    }

    pub(in crate::app) fn overview_error(self) -> ReadSignal<Option<String>> {
        self.overview_error.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: TrackingPanelCommand) {
        match command {
            TrackingPanelCommand::ClearAnnotations => self.clear_annotations(),
            TrackingPanelCommand::LoadAnnotations { dataset, objects } => {
                self.load_annotations(dataset, objects)
            }
            TrackingPanelCommand::MutateAnnotation {
                dataset,
                objects,
                change,
            } => self.mutate_annotation(dataset, objects, change),
            TrackingPanelCommand::LoadFeatures {
                dataset,
                objects,
                tracks,
                columns,
            } => self.load_features(dataset, objects, tracks, columns),
            TrackingPanelCommand::ClearFeatures => self.clear_features(),
            TrackingPanelCommand::LoadOverview {
                dataset,
                objects,
                query,
            } => self.load_overview(dataset, objects, query),
            TrackingPanelCommand::ClearOverview => self.clear_overview(),
            TrackingPanelCommand::ExportSeries { series } => self.export_series(&series),
            TrackingPanelCommand::Retire => self.retire(),
        }
    }

    fn export_series(self, series: &SeriesState) {
        let mut csv = String::from("track_id,t,elapsed_seconds,value\n");
        for line in &series.lines {
            for point in &line.points {
                csv.push_str(&format!(
                    "{},{},{},{}\n",
                    line.track_id,
                    point.t,
                    point
                        .elapsed
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    point
                        .value
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                ));
            }
        }
        let filename = format!(
            "{}-time-series.csv",
            series.column.clone().unwrap_or_else(|| "value".into())
        );
        if let Err(message) = download_bytes(csv.as_bytes(), &filename) {
            self.shell.fail(message);
        }
    }

    fn clear_annotations(self) {
        self.annotations_request.retire();
        self.annotations.set(LineageAnnotationSnapshot::default());
        self.annotation_loading.set(false);
        self.annotation_saving.set(false);
        self.annotation_error.set(None);
    }

    fn clear_features(self) {
        self.features_request.retire();
        self.feature_data.set(Vec::new());
        self.feature_loading.set(false);
        self.feature_error.set(None);
    }

    fn clear_overview(self) {
        self.overview_request.retire();
        self.features
            .dispatch_tracking(&TrackingCommand::LoadLineageOverview(Vec::new()));
        self.overview_loading.set(false);
        self.overview_error.set(None);
    }

    fn load_annotations(self, dataset: String, objects: String) {
        self.annotations.set(LineageAnnotationSnapshot::default());
        self.annotation_error.set(None);
        self.annotation_saving.set(false);
        self.annotation_loading.set(true);
        let Some(identity) = self.workspace_requests.identity() else {
            self.annotation_loading.set(false);
            return;
        };
        let key = AnnotationRequestKey {
            dataset: dataset.clone(),
            objects: objects.clone(),
        };
        let ticket = match self.annotations_request.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.annotation_loading.set(false);
                self.annotation_error.set(Some(js_error(error)));
                return;
            }
        };
        let target = tracking::tracking_annotations_target(&identity.origin, &dataset, &objects);
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.workspace_requests.accepts(&identity)
                || !self.annotations_request.accepts(&ticket)
            {
                return;
            }
            match result {
                Ok(snapshot) => self.annotations.set(snapshot),
                Err(error) => self.annotation_error.set(Some(error.to_string())),
            }
            self.annotation_loading.set(false);
            self.annotations_request.finish(&ticket);
        });
    }

    fn mutate_annotation(
        self,
        dataset: String,
        objects: String,
        change: LineageAnnotationOperation,
    ) {
        let Some(identity) = self.workspace_requests.identity() else {
            self.annotation_error.set(Some(
                "The dataset tab closed before the lineage edit started".into(),
            ));
            return;
        };
        let key = AnnotationRequestKey {
            dataset: dataset.clone(),
            objects: objects.clone(),
        };
        let ticket = match self.annotations_request.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.annotation_error.set(Some(js_error(error)));
                return;
            }
        };
        let target = tracking::tracking_annotations_target(&identity.origin, &dataset, &objects);
        let request = LineageMutationSnapshot {
            value: self.annotations.get_untracked(),
            request_generation: 1,
            saving: true,
            error: None,
        }
        .mutation(change);
        self.annotation_loading.set(false);
        self.annotation_saving.set(true);
        self.annotation_error.set(None);
        spawn_local(async move {
            let result =
                match route_target::<newvolim_api_contracts::endpoints::TrackingAnnotationsMutate>(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetTrackingPath { dataset, objects },
                    &newvolim_protocol::NoParameters {},
                ) {
                    Ok(target) => {
                        patch_route::<newvolim_api_contracts::endpoints::TrackingAnnotationsMutate>(
                            &target, &request,
                        )
                        .await
                    }
                    Err(error) => Err(error.into()),
                };
            if !self.workspace_requests.accepts(&identity)
                || !self.annotations_request.accepts(&ticket)
            {
                return;
            }
            self.annotation_saving.set(false);
            match result {
                Ok(snapshot) => self.annotations.set(snapshot),
                Err(error) => {
                    if let Ok(target) = target {
                        if let Ok(snapshot) = get_route(&target).await {
                            if self.workspace_requests.accepts(&identity)
                                && self.annotations_request.accepts(&ticket)
                            {
                                self.annotations.set(snapshot);
                            }
                        }
                    }
                    if self.workspace_requests.accepts(&identity)
                        && self.annotations_request.accepts(&ticket)
                    {
                        self.annotation_error.set(Some(error.to_string()));
                    }
                }
            }
            self.annotations_request.finish(&ticket);
        });
    }

    fn load_features(
        self,
        dataset: String,
        objects: String,
        tracks: Vec<u64>,
        columns: Vec<String>,
    ) {
        self.feature_data.set(Vec::new());
        self.feature_error.set(None);
        self.feature_loading.set(false);
        if columns.is_empty() {
            self.features_request.retire();
            return;
        }
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let key = FeatureRequestKey {
            dataset: dataset.clone(),
            objects: objects.clone(),
            tracks: tracks.clone(),
            columns: columns.clone(),
        };
        let ticket = match self.features_request.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.feature_error.set(Some(js_error(error)));
                return;
            }
        };
        self.feature_loading.set(true);
        let target = route_target::<newvolim_api_contracts::endpoints::TrackingSeriesBatch>(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetTrackingPath { dataset, objects },
            &newvolim_protocol::NoParameters {},
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => {
                    post_route(&target, &TrackingSeriesBatchRequest { tracks, columns }).await
                }
                Err(error) => Err(error.into()),
            };
            if !self.workspace_requests.accepts(&identity)
                || !self.features_request.accepts(&ticket)
            {
                return;
            }
            match result {
                Ok(data) => self.feature_data.set(data),
                Err(error) => self.feature_error.set(Some(error.to_string())),
            }
            self.feature_loading.set(false);
            self.features_request.finish(&ticket);
        });
    }

    fn load_overview(self, dataset: String, objects: String, query: TrackingOverviewQuery) {
        self.features
            .dispatch_tracking(&TrackingCommand::LoadLineageOverview(Vec::new()));
        self.overview_error.set(None);
        self.overview_loading.set(true);
        let Some(identity) = self.workspace_requests.identity() else {
            self.overview_loading.set(false);
            return;
        };
        let key = OverviewRequestKey {
            dataset: dataset.clone(),
            objects: objects.clone(),
            min_branches: query.min_branches,
            bubbles: query.bubbles,
            bubble_frames: query.bubble_frames,
        };
        let ticket = match self.overview_request.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.overview_loading.set(false);
                self.overview_error.set(Some(js_error(error)));
                return;
            }
        };
        let target = route_target::<newvolim_api_contracts::endpoints::TrackingOverview>(
            &identity.origin,
            &newvolim_api_contracts::endpoints::DatasetTrackingPath { dataset, objects },
            &query,
        );
        spawn_local(async move {
            let result = match target {
                Ok(target) => get_route_abortable(&target, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !self.workspace_requests.accepts(&identity)
                || !self.overview_request.accepts(&ticket)
            {
                return;
            }
            match result {
                Ok(list) => {
                    self.features
                        .dispatch_tracking(&TrackingCommand::LoadLineageOverview(list));
                }
                Err(error) => self.overview_error.set(Some(error.to_string())),
            }
            self.overview_loading.set(false);
            self.overview_request.finish(&ticket);
        });
    }

    fn retire(self) {
        self.annotations_request.retire();
        self.features_request.retire();
        self.overview_request.retire();
        self.annotation_loading.set(false);
        self.annotation_saving.set(false);
        self.feature_loading.set(false);
        self.overview_loading.set(false);
    }
}

impl super::Session {
    /// Compose tracking-panel authority inside the application layer.
    pub(in crate::app) fn tracking_panel_controller(self) -> TrackingPanelController {
        TrackingPanelController::new(
            self.workspace_requests,
            self.resources.features(),
            self.shell,
        )
    }
}
