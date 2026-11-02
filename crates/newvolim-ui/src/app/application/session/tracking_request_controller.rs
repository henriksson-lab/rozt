//! Request ownership for tracking trails and measurement series.

use super::requests::WorkspaceRequestController;
use super::resources::TrackingContextAuthority;
use super::shell_controller::SessionShellController;
use crate::app::core::browser_error::js_error;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::services::feature_store::FeatureDomainCommand;
use crate::app::services::feature_store::FeatureDomainStore;
use crate::app::services::http_client::{get_route, get_route_abortable};
use crate::measurement_gate::ObjectDisplayMode;
use crate::tracking_state::SeriesMode;
use crate::transport::core::RouteTarget;
use crate::transport::tracking::{self, PaneTrails};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    BandResponse, DetectionPoint, OrthogonalPlane as Plane, ReviewOperation, TrackSeries,
};

#[derive(Clone, Copy)]
pub(in crate::app) struct TrackingRequestController {
    contexts: TrackingContextAuthority,
    requests: WorkspaceRequestController,
    shell: SessionShellController,
    lineage_jump: RequestAuthority<(String, u64, bool)>,
}

impl TrackingRequestController {
    pub(in crate::app) fn new(
        contexts: TrackingContextAuthority,
        requests: WorkspaceRequestController,
        shell: SessionShellController,
    ) -> Self {
        Self {
            contexts,
            requests,
            shell,
            lineage_jump: RequestAuthority::new(),
        }
    }

    pub(in crate::app) fn jump_lineage(
        self,
        objects: String,
        track: u64,
        down: bool,
        centre: Callback<DetectionPoint>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let target = match tracking::tracking_track_target(
            context.origin(),
            context.dataset(),
            &objects,
            track,
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        let key = (objects.clone(), track, down);
        let ticket = match self.lineage_jump.issue(key) {
            Ok(ticket) => ticket,
            Err(error) => return self.shell.fail(js_error(error)),
        };
        let features = self.contexts.capture().features();
        spawn_local(async move {
            let result = get_route_abortable(&target, ticket.signal()).await;
            if !context.accepts() || !self.lineage_jump.accepts(&ticket) {
                return;
            }
            self.lineage_jump.finish(&ticket);
            match result {
                Ok(detail) => {
                    let still_selected =
                        features
                            .selected_track()
                            .get_untracked()
                            .is_some_and(|selection| {
                                selection.track_id == track && selection.objects == objects
                            });
                    if !still_selected {
                        return;
                    }
                    let point = if down {
                        detail.detections.first()
                    } else {
                        detail.detections.last()
                    };
                    if let Some(point) = point.cloned() {
                        centre.run(point);
                    }
                }
                Err(error) => self.shell.fail(format!("track {track}: {error}")),
            }
        });
    }

    pub(in crate::app) fn resolve_detection(
        self,
        objects: String,
        detection: u64,
        select: Callback<(String, u64)>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let target = match tracking::tracking_resolve_target(
            context.origin(),
            context.dataset(),
            &objects,
            detection,
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            match get_route(&target).await {
                Ok(resolved) if context.accepts() => select.run((objects, resolved.track_id)),
                Ok(_) => {}
                Err(error) if context.accepts() => {
                    self.shell.fail(format!("track lookup: {error}"))
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn load_track(
        self,
        objects: String,
        track: u64,
        commit: Callback<FeatureDomainCommand>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let detail = match tracking::tracking_track_target(
            context.origin(),
            context.dataset(),
            &objects,
            track,
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        let lineage = match tracking::tracking_lineage_target(
            context.origin(),
            context.dataset(),
            &objects,
            track,
            None,
            None,
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        let features = self.contexts.capture().features();
        spawn_local(async move {
            match get_route(&detail).await {
                Ok(detail) if context.accepts() => {
                    commit.run(FeatureDomainCommand::TrackDetailLoaded {
                        track_id: track,
                        detail,
                    })
                }
                Ok(_) => return,
                Err(error) if context.accepts() => {
                    self.shell.fail(format!("track {track}: {error}"))
                }
                Err(_) => return,
            }
            if let Ok(lineage) = get_route(&lineage).await {
                if context.accepts()
                    && features
                        .selected_track()
                        .get_untracked()
                        .is_some_and(|selection| {
                            selection.track_id == track && selection.objects == objects
                        })
                {
                    commit.run(FeatureDomainCommand::TrackLineageLoaded(lineage));
                }
            }
        });
    }

    pub(in crate::app) fn review_track(
        self,
        objects: String,
        detection: u64,
        operation: ReviewOperation,
        mutate: Callback<(String, Vec<u64>, ReviewOperation)>,
    ) {
        let Some(context) = self.requests.context() else {
            return;
        };
        let resolve = match tracking::tracking_resolve_target(
            context.origin(),
            context.dataset(),
            &objects,
            detection,
        ) {
            Ok(target) => target,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            let resolved = match get_route(&resolve).await {
                Ok(resolved) if context.accepts() => resolved,
                Ok(_) => return,
                Err(_) if context.accepts() => return self.shell.fail("track lookup failed"),
                Err(_) => return,
            };
            let target = match tracking::tracking_track_target(
                context.origin(),
                context.dataset(),
                &objects,
                resolved.track_id,
            ) {
                Ok(target) => target,
                Err(error) => return self.shell.fail(error.to_string()),
            };
            match get_route(&target).await {
                Ok(detail) if context.accepts() => mutate.run((
                    objects,
                    detail
                        .detections
                        .iter()
                        .filter_map(|point| point.id)
                        .collect(),
                    operation,
                )),
                Ok(_) => {}
                Err(error) if context.accepts() => self
                    .shell
                    .fail(format!("track {}: {error}", resolved.track_id)),
                Err(_) => {}
            }
        });
    }

    fn scoped_tracks(features: FeatureDomainStore) -> Vec<u64> {
        let Some(selection) = features.selected_track().get_untracked() else {
            return Vec::new();
        };
        let lineage = features.track_lineage().get_untracked();
        let in_lineage = |keep: &dyn Fn(i32) -> bool| {
            lineage
                .as_ref()
                .filter(|lineage| lineage.root == selection.track_id)
                .map(|lineage| {
                    lineage
                        .tracks
                        .iter()
                        .filter(|track| keep(track.generation))
                        .map(|track| track.track_id)
                        .collect()
                })
                .unwrap_or_else(|| vec![selection.track_id])
        };
        match selection.scope {
            crate::tracking_state::TrackScope::Track => vec![selection.track_id],
            crate::tracking_state::TrackScope::Ancestors => {
                in_lineage(&|generation| generation <= 0)
            }
            crate::tracking_state::TrackScope::Descendants => {
                in_lineage(&|generation| generation >= 0)
            }
            crate::tracking_state::TrackScope::Lineage => in_lineage(&|_| true),
        }
    }

    pub(in crate::app) fn load_trails(self, plane: Plane, bounds: [f64; 6]) {
        let context_stores = self.contexts.capture();
        let Some(context) = self.requests.context() else {
            return;
        };
        let features = context_stores.features();
        let settings = features.trail_settings().get_untracked();
        let generation = features.trail_generation().get(plane).wrapping_add(1);
        let sets = features.tracking().get_untracked();
        features.dispatch_domain(FeatureDomainCommand::BeginTrailPlane {
            plane,
            generation,
            clear: !settings.enabled || sets.is_empty(),
        });
        if !settings.enabled || sets.is_empty() {
            return;
        }
        let t = context_stores.workspace().timepoint.get_untracked();
        let selection = features.selected_track().get_untracked();
        let only = settings
            .selected_only
            .then(|| Self::scoped_tracks(features));
        let targets = sets
            .iter()
            .filter(|set| {
                only.is_none()
                    || selection
                        .as_ref()
                        .is_some_and(|s| s.objects == set.detections)
            })
            .map(|set| {
                let (back, forward) = settings.window();
                tracking::tracking_trails_target(
                    context.origin(),
                    context.dataset(),
                    &set.detections,
                    t,
                    back,
                    forward,
                    bounds,
                    settings.drift && set.has_drift,
                    only.as_deref(),
                    settings.any_time(),
                    settings.max_tracks(),
                )
            })
            .collect::<Result<Vec<_>, _>>();
        let targets = match targets {
            Ok(targets) => targets,
            Err(error) => return self.shell.fail(error.to_string()),
        };
        spawn_local(async move {
            let mut trails = PaneTrails::default();
            for target in targets {
                match get_route(&target).await {
                    Ok(response) => {
                        trails.segments.extend(response.segments);
                        trails.events.extend(response.events);
                    }
                    Err(error) if context.accepts() => {
                        self.shell.fail(format!("trails: {error}"));
                        return;
                    }
                    Err(_) => return,
                }
            }
            if context.accepts() && *features.trail_generation().get(plane) == generation {
                features.dispatch_domain(FeatureDomainCommand::LoadTrailPlane {
                    plane,
                    generation,
                    trails,
                });
            }
        });
    }

    pub(in crate::app) fn load_series(self) {
        let context_stores = self.contexts.capture();
        let Some(context) = self.requests.context() else {
            return;
        };
        let features = context_stores.features();
        let state = features.series().get_untracked();
        let objects = features
            .selected_track()
            .get_untracked()
            .map(|s| s.objects)
            .or_else(|| {
                features
                    .tracking()
                    .get_untracked()
                    .first()
                    .map(|set| set.detections.clone())
            });
        let Some(objects) = objects else { return };
        let Some(column) = state
            .column
            .clone()
            .or_else(|| Self::default_series_column(context_stores.measurements(), &objects))
        else {
            return;
        };
        enum Request {
            Tracks(RouteTarget<newvolim_api_contracts::endpoints::TrackingSeries>),
            Band(RouteTarget<newvolim_api_contracts::endpoints::TrackingBand>),
        }
        let request = match state.mode {
            SeriesMode::Track | SeriesMode::Lineage => {
                let tracks = if state.mode == SeriesMode::Track {
                    features
                        .selected_track()
                        .get_untracked()
                        .map(|s| vec![s.track_id])
                        .unwrap_or_default()
                } else {
                    let selected = features.selected_track().get_untracked();
                    features
                        .track_lineage()
                        .get_untracked()
                        .filter(|lineage| {
                            selected
                                .as_ref()
                                .is_some_and(|s| s.track_id == lineage.root)
                        })
                        .map(|lineage| lineage.tracks.iter().map(|track| track.track_id).collect())
                        .unwrap_or_default()
                };
                if tracks.is_empty() {
                    features.dispatch_domain(FeatureDomainCommand::SeriesCleared);
                    return;
                }
                match tracking::tracking_series_target(
                    context.origin(),
                    context.dataset(),
                    &objects,
                    &tracks,
                    &column,
                ) {
                    Ok(target) => Request::Tracks(target),
                    Err(error) => return self.shell.fail(error.to_string()),
                }
            }
            SeriesMode::Population => {
                let Some(bounds) = *context_stores
                    .measurements()
                    .last_plane_object_bounds()
                    .get(Plane::Xy)
                else {
                    return;
                };
                let gate = context_stores
                    .measurements()
                    .object_layers()
                    .get_untracked()
                    .into_iter()
                    .find(|layer| {
                        layer.summary.name == objects
                            && layer.display_mode == ObjectDisplayMode::Gated
                    })
                    .and(context_stores.measurements().gate_editor().get_untracked())
                    .filter(|editor| editor.object_name == objects)
                    .map(|editor| editor.gate);
                match tracking::tracking_band_target(
                    context.origin(),
                    context.dataset(),
                    &objects,
                    &column,
                    context_stores.workspace().timepoint.get_untracked(),
                    bounds,
                    gate.as_ref(),
                ) {
                    Ok(target) => Request::Band(target),
                    Err(error) => return self.shell.fail(error.to_string()),
                }
            }
        };
        features.dispatch_domain(FeatureDomainCommand::BeginSeries {
            mode: state.mode,
            column,
        });
        let mode = state.mode;
        spawn_local(async move {
            let result = match request {
                Request::Band(target) => get_route(&target)
                    .await
                    .map(|band: BandResponse| (band.lines.clone(), Some(band))),
                Request::Tracks(target) => get_route(&target)
                    .await
                    .map(|lines: Vec<TrackSeries>| (lines, None)),
            };
            if context.accepts() {
                features.dispatch_domain(FeatureDomainCommand::CompleteSeries {
                    mode,
                    result: result.map_err(|error| error.to_string()),
                });
            }
        });
    }

    fn default_series_column(
        measurements: crate::app::services::measurement_store::MeasurementDomainStore,
        objects: &str,
    ) -> Option<String> {
        let layer = measurements
            .object_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == objects)?;
        let numeric = layer
            .summary
            .columns
            .iter()
            .filter(|column| column.numeric)
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        ["measure_mean", "mean", "intensity_mean"]
            .iter()
            .find(|wanted| numeric.iter().any(|column| column == *wanted))
            .map(|column| (*column).to_owned())
            .or_else(|| {
                numeric
                    .into_iter()
                    .find(|column| !column.ends_with("_id") && column != "t_index")
            })
    }
}
