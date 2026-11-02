//! Headless tracking controller and asynchronous state transitions.

use std::collections::{BTreeMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;

use super::Session;
use crate::app::services::feature_store::{FeatureCommand, FeatureDomainCommand, LayerId};
use crate::app::services::http_client::{get_route, patch_route};
use crate::label_presentation::Label3dMode;
use crate::measurement_gate::ObjectDisplayMode;
use crate::tracking_lineage::{
    accepts_completion as accepts_lineage_completion, LineageMutationSnapshot,
};
use crate::transport::core::RouteTarget;
use crate::transport::tracking::{self, PaneTrails};
use newvolim_protocol::{
    BandResponse, DetectionPoint, GateClause, LabelInspection, ObjectColumn, ObjectOverlayRequest,
    OrthogonalPlane as Plane, PerPlane, RangeGate, ReviewOperation, TrackSeries, TrackStat,
    TrackingSummary, TrailOverlay,
};

use crate::tracking_state::{
    SeriesMode, TrackScope, TrackSelection, TrackingLabelStyles, TrailSpan,
};

impl Session {
    fn tracking_for(self, objects: &str) -> Option<TrackingSummary> {
        self.resources
            .features()
            .tracking()
            .get_untracked()
            .into_iter()
            .find(|set| set.detections == objects)
    }

    /// A clicked label pixel: a detections label resolves to its track, a track label is one.
    pub(in crate::app) fn select_track_from_label(self, label: &str, id: u64) {
        if id == 0 {
            return;
        }
        let sets = self.resources.features().tracking().get_untracked();
        if let Some(set) = sets
            .iter()
            .find(|set| set.track_label.as_deref() == Some(label))
        {
            self.select_track(set.detections.clone(), id);
        } else if let Some(set) = sets.iter().find(|set| set.label.as_deref() == Some(label)) {
            self.select_track_by_detection(set.detections.clone(), id);
        }
    }

    /// A clicked object row of a detections table.
    pub(in crate::app) fn select_track_from_object(self, objects: &str, row: &serde_json::Value) {
        let Some(set) = self.tracking_for(objects) else {
            return;
        };
        if let Some(track) = row
            .get("columns")
            .and_then(|columns| columns.get(&set.track_column))
            .and_then(serde_json::Value::as_f64)
        {
            self.select_track(objects.to_owned(), track as u64);
        }
    }

    pub(in crate::app) fn select_track_by_detection(self, objects: String, id: u64) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let target = match tracking::tracking_resolve_target(
            &identity.origin,
            &identity.route_name,
            &objects,
            id,
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            match get_route(&target).await {
                Ok(resolved) if self.workspace_requests.accepts(&identity) => {
                    self.select_track(objects, resolved.track_id)
                }
                Ok(_) => {}
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(format!("track lookup: {message}"))
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn select_track(self, objects: String, track: u64) {
        let scope = self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .map(|selection| selection.scope)
            .unwrap_or_default();
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::TrackSelectionChosen(TrackSelection {
                objects: objects.clone(),
                track_id: track,
                detail: None,
                scope,
            }));
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let features = self.resources.features();
        let detail_target = match tracking::tracking_track_target(
            &identity.origin,
            &identity.route_name,
            &objects,
            track,
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        let lineage_target = match tracking::tracking_lineage_target(
            &identity.origin,
            &identity.route_name,
            &objects,
            track,
            None,
            None,
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            match get_route(&detail_target).await {
                Ok(detail) if self.workspace_requests.accepts(&identity) => {
                    self.commit_tracking_transition(FeatureDomainCommand::TrackDetailLoaded {
                        track_id: track,
                        detail,
                    });
                }
                Ok(_) => return,
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(format!("track {track}: {message}"))
                }
                Err(_) => return,
            }
            if let Ok(lineage) = get_route(&lineage_target).await {
                if !self.workspace_requests.accepts(&identity)
                    || !features
                        .selected_track()
                        .get_untracked()
                        .is_some_and(|s| s.track_id == track && s.objects == objects)
                {
                    return;
                }
                self.commit_tracking_transition(FeatureDomainCommand::TrackLineageLoaded(lineage));
            }
        });
    }

    pub(in crate::app) fn clear_track(self) {
        let names: Vec<_> = self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .and_then(|s| self.tracking_for(&s.objects))
            .map(|s| s.label.into_iter().chain(s.track_label).collect())
            .unwrap_or_default();
        self.set_tracking_isolation(false);
        for layer in self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|l| names.contains(&l.summary.name))
        {
            self.dispatch_feature(FeatureCommand::ClearLabelSelection {
                layer: layer.id().clone(),
            });
        }
        self.commit_tracking_transition(FeatureDomainCommand::TrackSelectionCleared);
    }

    /// Make the selected track's detection at this timepoint the selected id of its label layer,
    /// so outline/isolation follows the track from frame to frame.
    pub(in crate::app) fn highlight_track_label(self) {
        let Some(selection) = self.resources.features().selected_track().get_untracked() else {
            return;
        };
        let Some(set) = self.tracking_for(&selection.objects) else {
            return;
        };
        let tracks = self.scoped_tracks();
        let t = self.resources.workspace().timepoint.get_untracked();
        for layer in self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|l| {
                set.label.as_deref() == Some(l.summary.name.as_str())
                    || set.track_label.as_deref() == Some(l.summary.name.as_str())
            })
        {
            let domain = layer.summary.identity_graph.as_ref().and_then(|g| {
                g.domains
                    .iter()
                    .find(|(_, d)| d.role == "track")
                    .map(|(k, v)| (k.clone(), v.scope))
            });
            let Some((domain, scope)) = domain else {
                continue;
            };
            // The raw XY tile IDs and selected IDs must use the same domain.
            self.dispatch_feature(FeatureCommand::SetColorDomain {
                layer: layer.id().clone(),
                value: Some(domain.clone()),
            });
            let inspections: Vec<_> = tracks
                .iter()
                .map(|id| LabelInspection {
                    id: *id,
                    name: None,
                    acronym: None,
                    fragment: None,
                    segment_map_revision: None,
                    stored_entity: None,
                    display_entity: Some(ngff_label_map::EntityKey {
                        domain: domain.clone(),
                        id: match scope {
                            ngff_label_map::IdScope::Dataset => {
                                ngff_label_map::ScopedId::dataset(*id)
                            }
                            ngff_label_map::IdScope::Timepoint => {
                                ngff_label_map::ScopedId::at_time(t, *id)
                            }
                        },
                    }),
                    related_entities: Default::default(),
                })
                .collect();
            self.dispatch_feature(FeatureCommand::ClearLabelSelection {
                layer: layer.id().clone(),
            });
            for inspection in inspections {
                self.dispatch_feature(FeatureCommand::SelectLabel {
                    layer: layer.id().clone(),
                    value: inspection,
                    additive: true,
                });
            }
        }
        self.sync_tracking_isolation();
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::FeatureGenerationChanged,
        );
        self.resources.runtime().apply(
            crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TilesInvalidated,
        );
    }

    /// Everything time-dependent the tracking views own, after a timepoint change.
    pub(in crate::app) fn on_tracking_timepoint(self) {
        self.highlight_track_label();
        self.reload_trails();
        if self.resources.features().series().get_untracked().mode == SeriesMode::Population {
            self.load_series();
        }
        // A gate scoped to the current frame follows the timepoint.
        let t = self.resources.workspace().timepoint.get_untracked();
        let changed =
            self.resources
                .measurements()
                .gate_editor()
                .with_untracked(|editor| {
                    editor.as_ref().is_some_and(|editor| {
                        editor.gate.all.iter().any(
                            |clause| matches!(clause, GateClause::Frame { frame } if frame.t != t),
                        )
                    })
                });
        if changed {
            self.resources.measurements().apply(
                crate::app::services::measurement_store::MeasurementCommand::Gate(
                    crate::app::services::measurement_store::GateTransition::FrameAdvanced(t),
                ),
            );
            self.gates.request_plot();
        }
    }

    /// Step to the previous (`-1`) or next (`1`) timepoint at which the selected track exists,
    /// centred on it.
    pub(in crate::app) fn step_track(self, direction: i32) {
        let Some(detail) = self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .and_then(|s| s.detail)
        else {
            return;
        };
        let t = self.resources.workspace().timepoint.get_untracked();
        let next = if direction < 0 {
            detail.detections.iter().rev().find(|d| d.t < t)
        } else {
            detail.detections.iter().find(|d| d.t > t)
        };
        if let Some(point) = next.cloned() {
            self.set_timepoint(point.t);
            self.centre_on(&point);
        }
    }

    /// Move the selection to the parent (`false`) or child (`true`). At a division, repeated
    /// presses cycle through the children.
    pub(in crate::app) fn jump_lineage(self, down: bool) {
        let Some(selection) = self.resources.features().selected_track().get_untracked() else {
            return;
        };
        let Some(detail) = selection.detail else {
            return;
        };
        let edges = if down {
            &detail.children
        } else {
            &detail.parents
        };
        let Some(edge) = edges.first() else {
            return;
        };
        let target = edge.track;
        let objects = selection.objects.clone();
        self.select_track(objects.clone(), target);
        // Jump to where the new track begins (down) or ends (up).
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let request_target = match tracking::tracking_track_target(
            &identity.origin,
            &identity.route_name,
            &objects,
            target,
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            if let Ok(detail) = get_route(&request_target).await {
                if !self.workspace_requests.accepts(&identity) {
                    return;
                }
                let point = if down {
                    detail.detections.first()
                } else {
                    detail.detections.last()
                };
                if let Some(point) = point.cloned() {
                    self.set_timepoint(point.t);
                    self.centre_on(&point);
                }
            }
        });
    }

    fn centre_on(self, point: &DetectionPoint) {
        let z = self.resources.workspace().focus.get_untracked()[2];
        self.centre_object([point.x, point.y, if point.z == 0.0 { z } else { point.z }]);
    }

    /// The tracks the selection's scope covers, from the loaded lineage.
    fn scoped_tracks(self) -> Vec<u64> {
        let Some(selection) = self.resources.features().selected_track().get_untracked() else {
            return Vec::new();
        };
        let lineage = self.resources.features().track_lineage().get_untracked();
        let in_lineage = |keep: &dyn Fn(i32) -> bool| -> Vec<u64> {
            lineage
                .as_ref()
                .filter(|lineage| lineage.root == selection.track_id)
                .map(|lineage| {
                    lineage
                        .tracks
                        .iter()
                        .filter(|t| keep(t.generation))
                        .map(|t| t.track_id)
                        .collect()
                })
                .unwrap_or_else(|| vec![selection.track_id])
        };
        match selection.scope {
            TrackScope::Track => vec![selection.track_id],
            TrackScope::Ancestors => in_lineage(&|g| g <= 0),
            TrackScope::Descendants => in_lineage(&|g| g >= 0),
            TrackScope::Lineage => in_lineage(&|_| true),
        }
    }

    pub(in crate::app) fn reload_trails(self) {
        // 3D trails travel with the marker request, so a 3D frame redraws them.
        if self
            .resources
            .features()
            .trail_settings()
            .get_untracked()
            .in_3d
        {
            self.request_volume();
        }
        if self
            .resources
            .measurements()
            .last_plane_object_bounds()
            .iter()
            .all(|(_, bounds)| bounds.is_none())
            && !self
                .resources
                .features()
                .trail_settings()
                .get_untracked()
                .enabled
        {
            self.resources
                .features()
                .dispatch_domain(FeatureDomainCommand::TrailsLoaded(PerPlane::from_fn(
                    |_| PaneTrails::default(),
                )));
        }
        if self
            .resources
            .features()
            .trail_settings()
            .get_untracked()
            .enabled
            && self
                .resources
                .measurements()
                .last_plane_object_bounds()
                .xy
                .is_none()
        {
            if let Some(shape) = self.resources.workspace().voxel_shape.get_untracked() {
                let z = self.resources.workspace().crosshair.get_untracked()[2] as f64;
                self.load_trails(
                    Plane::Xy,
                    [0., shape[0] as f64, 0., shape[1] as f64, z, z + 1.],
                );
            }
        }
        for (plane, bounds) in self
            .resources
            .measurements()
            .last_plane_object_bounds()
            .iter()
        {
            if let Some(bounds) = *bounds {
                self.load_trails(plane, bounds);
            }
        }
    }

    /// The 3D trail request for an object layer, when it is a tracking result's detections and
    /// 3D trails are on.
    pub(in crate::app) fn trail_overlay(
        self,
        objects: &str,
        pixel_ratio: f32,
    ) -> Option<TrailOverlay> {
        let settings = self.resources.features().trail_settings().get_untracked();
        if !settings.in_3d {
            return None;
        }
        let set = self
            .resources
            .features()
            .tracking()
            .get_untracked()
            .into_iter()
            .find(|set| set.detections == objects)?;
        let only = if settings.selected_only {
            // Selected-only with no selection in this table draws nothing.
            let selection = self.resources.features().selected_track().get_untracked()?;
            if selection.objects != objects {
                return None;
            }
            Some(self.scoped_tracks())
        } else {
            None
        };
        let (back, forward) = settings.window();
        Some(TrailOverlay {
            back,
            forward,
            drift: settings.drift && set.has_drift,
            width_pixels: 2.0 * pixel_ratio,
            max_tracks: settings.max_tracks(),
            only,
            any_time: settings.any_time(),
        })
    }

    /// Trails of every tracking result for `plane`'s viewport `bounds` (XYZ voxel
    /// ranges, the cut axis a slab around the slice) at the current timepoint.
    pub(in crate::app) fn load_trails(self, plane: Plane, bounds: [f64; 6]) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let features = self.resources.features();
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
        let origin = identity.origin.clone();
        let dataset = identity.route_name.clone();
        let t = self.resources.workspace().timepoint.get_untracked();
        let selection = self.resources.features().selected_track().get_untracked();
        let only = settings.selected_only.then(|| self.scoped_tracks());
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
                    &origin,
                    &dataset,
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
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            let mut trails = PaneTrails::default();
            for target in targets {
                match get_route(&target).await {
                    Ok(response) => {
                        trails.segments.extend(response.segments);
                        trails.events.extend(response.events);
                    }
                    Err(message) => {
                        self.fail(format!("trails: {message}"));
                        return;
                    }
                }
            }
            if self.workspace_requests.accepts(&identity)
                && *features.trail_generation().get(plane) == generation
            {
                features.dispatch_domain(FeatureDomainCommand::LoadTrailPlane {
                    plane,
                    generation,
                    trails,
                });
            }
        });
    }

    /// The time series the panel shows, for its mode and column.
    pub(in crate::app) fn load_series(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let features = self.resources.features();
        let state = features.series().get_untracked();
        let dataset = identity.route_name.clone();
        let origin = identity.origin.clone();
        let objects = self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .map(|s| s.objects)
            .or_else(|| {
                self.resources
                    .features()
                    .tracking()
                    .get_untracked()
                    .first()
                    .map(|set| set.detections.clone())
            });
        let Some(objects) = objects else {
            return;
        };
        let Some(column) = state
            .column
            .clone()
            .or_else(|| default_series_column(self, &objects))
        else {
            return;
        };
        enum SeriesRequest {
            Tracks(RouteTarget<newvolim_api_contracts::endpoints::TrackingSeries>),
            Band(RouteTarget<newvolim_api_contracts::endpoints::TrackingBand>),
        }
        let request = match state.mode {
            SeriesMode::Track | SeriesMode::Lineage => {
                let tracks = if state.mode == SeriesMode::Track {
                    self.resources
                        .features()
                        .selected_track()
                        .get_untracked()
                        .map(|s| vec![s.track_id])
                        .unwrap_or_default()
                } else {
                    let previous = self.resources.features().selected_track().get_untracked();
                    let tracks = self
                        .resources
                        .features()
                        .track_lineage()
                        .get_untracked()
                        .filter(|l| previous.as_ref().is_some_and(|s| s.track_id == l.root))
                        .map(|l| l.tracks.iter().map(|t| t.track_id).collect())
                        .unwrap_or_default();
                    tracks
                };
                if tracks.is_empty() {
                    self.resources
                        .features()
                        .dispatch_domain(FeatureDomainCommand::SeriesCleared);
                    return;
                }
                match tracking::tracking_series_target(
                    &origin, &dataset, &objects, &tracks, &column,
                ) {
                    Ok(target) => SeriesRequest::Tracks(target),
                    Err(message) => return self.fail(message.to_string()),
                }
            }
            SeriesMode::Population => {
                let Some(bounds) = *self
                    .resources
                    .measurements()
                    .last_plane_object_bounds()
                    .get(Plane::Xy)
                else {
                    return;
                };
                let gate = self
                    .resources
                    .measurements()
                    .object_layers()
                    .get_untracked()
                    .into_iter()
                    .find(|layer| {
                        layer.summary.name == objects
                            && layer.display_mode == ObjectDisplayMode::Gated
                    })
                    .and(self.resources.measurements().gate_editor().get_untracked())
                    .filter(|editor| editor.object_name == objects)
                    .map(|editor| editor.gate);
                match tracking::tracking_band_target(
                    &origin,
                    &dataset,
                    &objects,
                    &column,
                    self.resources.workspace().timepoint.get_untracked(),
                    bounds,
                    gate.as_ref(),
                ) {
                    Ok(target) => SeriesRequest::Band(target),
                    Err(message) => return self.fail(message.to_string()),
                }
            }
        };
        self.resources
            .features()
            .dispatch_domain(FeatureDomainCommand::BeginSeries {
                mode: state.mode,
                column: column.clone(),
            });
        let mode = state.mode;
        spawn_local(async move {
            let result = match request {
                SeriesRequest::Band(target) => get_route(&target)
                    .await
                    .map(|band: BandResponse| (band.lines.clone(), Some(band))),
                SeriesRequest::Tracks(target) => get_route(&target)
                    .await
                    .map(|lines: Vec<TrackSeries>| (lines, None)),
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            features.dispatch_domain(FeatureDomainCommand::CompleteSeries {
                mode,
                result: result.map_err(|message| message.to_string()),
            });
        });
    }

    /// Include or exclude every detection of the track the detection `id` belongs to.
    pub(in crate::app) fn review_whole_track(
        self,
        objects: String,
        id: u64,
        operation: ReviewOperation,
    ) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let resolve = match tracking::tracking_resolve_target(
            &identity.origin,
            &identity.route_name,
            &objects,
            id,
        ) {
            Ok(target) => target,
            Err(message) => return self.fail(message.to_string()),
        };
        spawn_local(async move {
            let Ok(resolved) = get_route(&resolve).await else {
                if self.workspace_requests.accepts(&identity) {
                    self.fail("track lookup failed");
                }
                return;
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            let target = match tracking::tracking_track_target(
                &identity.origin,
                &identity.route_name,
                &objects,
                resolved.track_id,
            ) {
                Ok(target) => target,
                Err(message) => {
                    self.fail(message.to_string());
                    return;
                }
            };
            match get_route(&target).await {
                Ok(detail) if self.workspace_requests.accepts(&identity) => {
                    let ids = detail.detections.iter().filter_map(|d| d.id).collect();
                    self.mutate_object_review(objects, ids, operation);
                }
                Ok(_) => {}
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(format!("track {}: {message}", resolved.track_id))
                }
                Err(_) => {}
            }
        });
    }

    /// Scope the open gate to the current timepoint (`true`) or to every timepoint.
    pub(in crate::app) fn set_gate_frame_scope(self, current_frame: bool) {
        let t = self.resources.workspace().timepoint.get_untracked();
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Gate(
                crate::app::services::measurement_store::GateTransition::FrameScopeSet {
                    current: current_frame,
                    timepoint: t,
                },
            ),
        );
        self.gates.request_plot();
    }

    pub(in crate::app) fn add_track_gate(self, column: String, stat: String, min: f64, max: f64) {
        let Ok(stat) = serde_json::from_value::<TrackStat>(serde_json::Value::String(stat)) else {
            return;
        };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Gate(
                crate::app::services::measurement_store::GateTransition::TrackGateAdded {
                    column,
                    stat,
                    min,
                    max,
                },
            ),
        );
        self.gates.request_plot();
    }
}

fn default_series_column(session: Session, objects: &str) -> Option<String> {
    let layer = session
        .resources
        .measurements()
        .object_layers()
        .get_untracked()
        .into_iter()
        .find(|layer| layer.summary.name == objects)?;
    let numeric: Vec<String> = layer
        .summary
        .columns
        .iter()
        .filter(|c| c.numeric)
        .map(|c| c.name.clone())
        .collect();
    ["measure_mean", "mean", "intensity_mean"]
        .iter()
        .find(|wanted| numeric.iter().any(|c| c == *wanted))
        .map(|c| (*c).to_owned())
        .or_else(|| {
            numeric
                .into_iter()
                .find(|c| !c.ends_with("_id") && c != "t_index")
        })
}

impl Session {
    fn commit_tracking_transition(self, command: FeatureDomainCommand) {
        let effects = self.resources.features().dispatch_domain(command);
        self.execute_feature_effects(effects);
    }

    pub(in crate::app) fn select_lineage(self, objects: String, root: u64) {
        self.select_track(objects, root);
        self.set_tracking_scope(TrackScope::Lineage);
    }

    pub(in crate::app) fn set_tracking_scope(self, scope: TrackScope) {
        self.commit_tracking_transition(FeatureDomainCommand::TrackScopeChanged(scope));
    }

    pub(in crate::app) fn change_series_mode(self, mode: SeriesMode) {
        self.commit_tracking_transition(FeatureDomainCommand::SeriesModeChanged(mode));
    }

    pub(in crate::app) fn change_series_column(self, column: String) {
        self.commit_tracking_transition(FeatureDomainCommand::SeriesColumnChanged(column));
    }

    pub(in crate::app) fn set_tracking_drift_compensation(self, enabled: bool) {
        self.commit_tracking_transition(FeatureDomainCommand::TrailDriftCompensationChanged(
            enabled,
        ));
    }

    pub(in crate::app) fn set_tracking_paths(self, enabled: bool) {
        self.commit_tracking_transition(FeatureDomainCommand::TrailPathsVisibilityChanged(enabled));
    }

    pub(in crate::app) fn reveal_tracking_objects(self) {
        let names: Vec<_> = self
            .resources
            .features()
            .tracking()
            .get_untracked()
            .iter()
            .map(|summary| summary.detections.clone())
            .collect();
        for layer in self
            .resources
            .measurements()
            .object_layers()
            .get_untracked()
            .into_iter()
            .filter(|layer| names.contains(&layer.summary.name))
        {
            self.dispatch_feature(FeatureCommand::SetObjectVisible {
                layer: layer.id().clone(),
                value: true,
            });
        }
    }

    pub(in crate::app) fn set_tracking_isolation(self, enabled: bool) {
        let enabled = enabled
            && self
                .resources
                .features()
                .selected_track()
                .get_untracked()
                .is_some();
        self.commit_tracking_transition(FeatureDomainCommand::TrailIsolationChanged(enabled));
    }

    pub(in crate::app) fn sync_tracking_isolation(self) {
        if !self
            .resources
            .features()
            .trail_settings()
            .get_untracked()
            .selected_only
        {
            if let Some(saved) = self.resources.features().tracking_label_styles() {
                for (name, visible, isolate, all, selected) in saved {
                    if let Some(layer) = self
                        .resources
                        .features()
                        .label_layers()
                        .get_untracked()
                        .into_iter()
                        .find(|l| l.summary.name == name)
                    {
                        let mut value = layer.clone().into_domains().2;
                        value.visible = visible;
                        value.isolate = isolate;
                        value.all_3d = all;
                        value.selected_3d = selected;
                        self.dispatch_feature(FeatureCommand::LabelPresentationChanged {
                            layer: layer.id().clone(),
                            value,
                        });
                    }
                }
                self.resources
                    .features()
                    .dispatch_domain(FeatureDomainCommand::TrackingLabelStylesChanged(None));
            }
            return;
        }
        let Some(selection) = self.resources.features().selected_track().get_untracked() else {
            return;
        };
        let Some(set) = self.tracking_for(&selection.objects) else {
            return;
        };
        let names: Vec<_> = set
            .label
            .iter()
            .chain(set.track_label.iter())
            .cloned()
            .collect();
        if self.resources.features().tracking_label_styles().is_none() {
            let saved = self
                .resources
                .features()
                .label_layers()
                .get_untracked()
                .iter()
                .filter(|l| names.contains(&l.summary.name))
                .map(|l| {
                    (
                        l.summary.name.clone(),
                        l.visible,
                        l.isolate,
                        l.all_3d,
                        l.selected_3d,
                    )
                })
                .collect();
            self.resources.features().dispatch_domain(
                FeatureDomainCommand::TrackingLabelStylesChanged(Some(saved)),
            );
        }
        for l in self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .filter(|l| names.contains(&l.summary.name))
        {
            let mut value = l.clone().into_domains().2;
            value.isolate = true;
            value.all_3d = Label3dMode::Hidden;
            if set.label.as_deref() == Some(l.summary.name.as_str()) {
                value.visible = true;
                value.selected_3d = Label3dMode::Filled { shaded: true };
            } else {
                value.selected_3d = Label3dMode::Hidden;
            }
            self.dispatch_feature(FeatureCommand::LabelPresentationChanged {
                layer: l.id().clone(),
                value,
            });
        }
    }

    pub(in crate::app) fn tracking_point_filter(
        self,
        objects: &str,
        columns: &[ObjectColumn],
    ) -> Option<(usize, HashSet<u64>)> {
        if !self
            .resources
            .features()
            .trail_settings()
            .get_untracked()
            .selected_only
        {
            return None;
        }
        let set = self.tracking_for(objects)?;
        let index = columns
            .iter()
            .position(|c| c.name == set.track_column)
            .unwrap_or(usize::MAX);
        let ids = if self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .is_some_and(|s| s.objects == objects)
        {
            self.scoped_tracks().into_iter().collect()
        } else {
            HashSet::new()
        };
        Some((index, ids))
    }

    pub(in crate::app) fn restrict_tracking_overlay(
        self,
        request: newvolim_protocol::ObjectOverlayRequest,
    ) -> Vec<newvolim_protocol::ObjectOverlayRequest> {
        if !self
            .resources
            .features()
            .trail_settings()
            .get_untracked()
            .selected_only
        {
            return vec![request];
        }
        let Some(set) = self.tracking_for(&request.name) else {
            return vec![request];
        };
        if !self
            .resources
            .features()
            .selected_track()
            .get_untracked()
            .is_some_and(|s| s.objects == request.name)
        {
            return Vec::new();
        }
        self.scoped_tracks()
            .into_iter()
            .map(|id| {
                let mut r = request.clone();
                r.selected_id = None;
                r.trails = self.trail_overlay(
                    &request.name,
                    web_sys::window()
                        .map(|window| window.device_pixel_ratio())
                        .unwrap_or(1.0)
                        .max(0.5) as f32,
                );
                let mut gate = r.gate.clone().unwrap_or_default();
                gate.all.push(GateClause::Range {
                    range: RangeGate {
                        column: set.track_column.clone(),
                        min: id as f64,
                        max: id as f64,
                    },
                });
                r.gate = Some(gate);
                if let Some(trails) = r.trails.as_mut() {
                    trails.only = Some(vec![id]);
                }
                r
            })
            .collect()
    }
}
