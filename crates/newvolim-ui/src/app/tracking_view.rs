//! Tracking and lineage in the viewer (`LINEAGE_PLAN.md`, items 4 and 6–11): the selected
//! track and how it follows the timepoint, trails, the lineage and time-series panes, the
//! gate's time and track scopes, whole-track review, and the plate grid.
//!
//! A child of `app`, so it shares the session's private plumbing; everything it loads goes
//! through the server's `tracking/` routes, and nothing here holds a whole table.

use std::collections::{BTreeMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use super::{download_bytes, get_json, ObjectDisplayMode, PanePreset, Plane, Session};
use crate::api::*;
use newvolim_protocol::TrailOverlay;

/// Which part of the lineage around the selected track the trails and series cover.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TrackScope {
    #[default]
    Track,
    Ancestors,
    Descendants,
    Lineage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackSelection {
    /// The detections table.
    pub objects: String,
    pub track_id: u64,
    pub detail: Option<TrackDetail>,
    pub scope: TrackScope,
}

/// How much of each track a trail covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrailSpan {
    /// `back` and `ahead` timepoints around the current one, for the tracks present now.
    #[default]
    Recent,
    /// The whole of every track present now.
    WholeTracks,
    /// The whole of every track that is in view at any time.
    WholeMovie,
}

impl TrailSpan {
    pub const ALL: [TrailSpan; 3] = [Self::Recent, Self::WholeTracks, Self::WholeMovie];

    pub fn key(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::WholeTracks => "tracks",
            Self::WholeMovie => "movie",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::WholeTracks => "whole tracks",
            Self::WholeMovie => "all tracks, whole movie",
        }
    }
}

/// Larger than any series: the server clamps it to what exists.
const WHOLE_SERIES: u32 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailSettings {
    /// Trails in the XY slice.
    pub enabled: bool,
    /// Trails in the 3D view, drawn with the detection markers.
    pub in_3d: bool,
    /// Timepoints behind and ahead of the current one.
    pub back: u32,
    pub forward: u32,
    /// Move every trail point into the current timepoint's stage position.
    pub drift: bool,
    /// Draw only the selected track (and its scope), over the whole movie.
    pub selected_only: bool,
    pub span: TrailSpan,
}

impl TrailSettings {
    /// Timepoints behind and ahead of the current one that trails cover.
    pub fn window(&self) -> (u32, u32) {
        if self.selected_only || self.span != TrailSpan::Recent {
            (WHOLE_SERIES, WHOLE_SERIES)
        } else {
            (self.back, self.forward)
        }
    }

    /// Tracks in view at any time, not only those present at the current timepoint.
    pub fn any_time(&self) -> bool {
        !self.selected_only && self.span == TrailSpan::WholeMovie
    }

    /// Most tracks one request draws.
    pub fn max_tracks(&self) -> u32 {
        if self.any_time() {
            10_000
        } else {
            2_000
        }
    }
}

impl Default for TrailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            in_3d: false,
            back: 5,
            forward: 0,
            drift: true,
            selected_only: false,
            span: TrailSpan::Recent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SeriesMode {
    #[default]
    Track,
    Lineage,
    /// Tracks with a detection in view at the current timepoint, as a band plus thin lines.
    Population,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeriesState {
    pub mode: SeriesMode,
    pub column: Option<String>,
    pub lines: Vec<TrackSeries>,
    pub band: Option<BandResponse>,
    pub loading: bool,
    pub error: Option<String>,
}

/// Columns whose values are identities: coloured categorically by default.
pub fn is_identity_column(
    name: &str,
    summary: &ObjectSummary,
    tracking: &[TrackingSummary],
) -> bool {
    summary.identity_column.as_deref() == Some(name)
        || matches!(
            name,
            "track_id" | "parent_track_id" | "first_id" | "last_id" | "label_id" | "detection_id"
        )
        || tracking
            .iter()
            .any(|set| set.detections == summary.name && set.track_column == name)
}

impl Session {
    fn tracking_for(self, objects: &str) -> Option<TrackingSummary> {
        self.tracking
            .get_untracked()
            .into_iter()
            .find(|set| set.detections == objects)
    }

    /// A clicked label pixel: a detections label resolves to its track, a track label is one.
    pub(super) fn select_track_from_label(self, label: &str, id: u64) {
        if id == 0 {
            return;
        }
        let sets = self.tracking.get_untracked();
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
    pub(super) fn select_track_from_object(self, objects: &str, row: &serde_json::Value) {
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

    pub(super) fn select_track_by_detection(self, objects: String, id: u64) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = tracking_resolve_url(&self.origin.get_untracked(), &dataset, &objects, id);
        spawn_local(async move {
            match get_json::<Resolved>(&url).await {
                Ok(resolved) => self.select_track(objects, resolved.track_id),
                Err(message) => self.fail(format!("track lookup: {message}")),
            }
        });
    }

    pub(super) fn select_track(self, objects: String, track: u64) {
        let scope = self
            .selected_track
            .get_untracked()
            .map(|selection| selection.scope)
            .unwrap_or_default();
        self.selected_track.set(Some(TrackSelection {
            objects: objects.clone(),
            track_id: track,
            detail: None,
            scope,
        }));
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let detail_url = tracking_track_url(&origin, &dataset, &objects, track);
        let lineage_url = tracking_lineage_url(&origin, &dataset, &objects, track, None, None);
        spawn_local(async move {
            match get_json::<TrackDetail>(&detail_url).await {
                Ok(detail) => {
                    self.selected_track.update(|selection| {
                        if let Some(selection) = selection.as_mut().filter(|s| s.track_id == track)
                        {
                            selection.detail = Some(detail);
                        }
                    });
                    self.highlight_track_label();
                    self.load_series();
                    self.reload_trails();
                }
                Err(message) => self.fail(format!("track {track}: {message}")),
            }
            if let Ok(lineage) = get_json::<LineageResponse>(&lineage_url).await {
                self.track_lineage.set(Some(lineage));
                self.reload_trails();
                if self.series.get_untracked().mode == SeriesMode::Lineage {
                    self.load_series();
                }
            }
        });
    }

    pub(super) fn clear_track(self) {
        self.selected_track.set(None);
        self.track_lineage.set(None);
        self.reload_trails();
        self.series.update(|series| {
            series.lines.clear();
        });
    }

    /// The selected track's detection at the current timepoint, if it has one.
    fn current_detection(self) -> Option<DetectionPoint> {
        let t = self.timepoint.get_untracked();
        self.selected_track
            .get_untracked()?
            .detail?
            .detections
            .into_iter()
            .find(|d| d.t == t)
    }

    /// Make the selected track's detection at this timepoint the selected id of its label layer,
    /// so outline/isolation follows the track from frame to frame.
    fn highlight_track_label(self) {
        let Some(selection) = self.selected_track.get_untracked() else {
            return;
        };
        let Some(label) = self
            .tracking_for(&selection.objects)
            .and_then(|set| set.label)
        else {
            return;
        };
        let id = self.current_detection().and_then(|d| d.id).unwrap_or(0);
        let timepoint = self.timepoint.get_untracked();
        self.label_layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == label) {
                let track_entity = layer.summary.identity_graph.as_ref().and_then(|graph| {
                    graph.domains.iter().find_map(|(domain, description)| {
                        (description.role == "track").then(|| ngff_label_map::EntityKey {
                            domain: domain.clone(),
                            id: match description.scope {
                                ngff_label_map::IdScope::Dataset => {
                                    ngff_label_map::ScopedId::dataset(selection.track_id)
                                }
                                ngff_label_map::IdScope::Timepoint => {
                                    ngff_label_map::ScopedId::at_time(timepoint, selection.track_id)
                                }
                            },
                        })
                    })
                });
                layer.selected = Some(LabelInspection {
                    id,
                    name: None,
                    acronym: None,
                    fragment: None,
                    segment_map_revision: None,
                    stored_entity: None,
                    display_entity: track_entity,
                    related_entities: Default::default(),
                });
            }
        });
        self.feature_generation.update(|v| *v = v.wrapping_add(1));
    }

    /// Everything time-dependent the tracking views own, after a timepoint change.
    pub(super) fn on_tracking_timepoint(self) {
        self.highlight_track_label();
        self.reload_trails();
        if self.series.get_untracked().mode == SeriesMode::Population {
            self.load_series();
        }
        // A gate scoped to the current frame follows the timepoint.
        let t = self.timepoint.get_untracked();
        let mut changed = false;
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                for clause in &mut editor.gate.all {
                    if let GateClause::Frame { frame } = clause {
                        if frame.t != t {
                            frame.t = t;
                            changed = true;
                        }
                    }
                }
            }
        });
        if changed {
            self.request_gate_plot();
        }
    }

    /// Step to the previous (`-1`) or next (`1`) timepoint at which the selected track exists,
    /// centred on it.
    pub(super) fn step_track(self, direction: i32) {
        let Some(detail) = self.selected_track.get_untracked().and_then(|s| s.detail) else {
            return;
        };
        let t = self.timepoint.get_untracked();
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
    pub(super) fn jump_lineage(self, down: bool) {
        let Some(selection) = self.selected_track.get_untracked() else {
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
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = tracking_track_url(&self.origin.get_untracked(), &dataset, &objects, target);
        spawn_local(async move {
            if let Ok(detail) = get_json::<TrackDetail>(&url).await {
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
        let z = self.focus.get_untracked()[2];
        self.centre_object([point.x, point.y, if point.z == 0.0 { z } else { point.z }]);
    }

    /// The tracks the selection's scope covers, from the loaded lineage.
    fn scoped_tracks(self) -> Vec<u64> {
        let Some(selection) = self.selected_track.get_untracked() else {
            return Vec::new();
        };
        let lineage = self.track_lineage.get_untracked();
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

    pub(super) fn reload_trails(self) {
        // 3D trails travel with the marker request, so a 3D frame redraws them.
        if self.trail_settings.get_untracked().in_3d {
            self.request_volume();
        }
        if self
            .last_plane_object_bounds
            .get_value()
            .iter()
            .all(|(_, bounds)| bounds.is_none())
            && !self.trail_settings.get_untracked().enabled
        {
            self.trails
                .set(PerPlane::from_fn(|_| PaneTrails::default()));
        }
        for (plane, bounds) in self.last_plane_object_bounds.get_value().iter() {
            if let Some(bounds) = *bounds {
                self.load_trails(plane, bounds);
            }
        }
    }

    /// The 3D trail request for an object layer, when it is a tracking result's detections and
    /// 3D trails are on.
    pub(super) fn trail_overlay(self, objects: &str, pixel_ratio: f32) -> Option<TrailOverlay> {
        let settings = self.trail_settings.get_untracked();
        if !settings.in_3d {
            return None;
        }
        let set = self
            .tracking
            .get_untracked()
            .into_iter()
            .find(|set| set.detections == objects)?;
        let only = if settings.selected_only {
            // Selected-only with no selection in this table draws nothing.
            let selection = self.selected_track.get_untracked()?;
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
    pub(super) fn load_trails(self, plane: Plane, bounds: [f64; 6]) {
        let settings = self.trail_settings.get_untracked();
        let generation = self.trail_generation.get_value().get(plane).wrapping_add(1);
        self.trail_generation
            .update_value(|stored| *stored.get_mut(plane) = generation);
        let sets = self.tracking.get_untracked();
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        if !settings.enabled || sets.is_empty() {
            self.trails
                .update(|trails| *trails.get_mut(plane) = PaneTrails::default());
            return;
        }
        let origin = self.origin.get_untracked();
        let t = self.timepoint.get_untracked();
        let selection = self.selected_track.get_untracked();
        let only = settings.selected_only.then(|| self.scoped_tracks());
        let urls: Vec<String> = sets
            .iter()
            .filter(|set| {
                only.is_none()
                    || selection
                        .as_ref()
                        .is_some_and(|s| s.objects == set.detections)
            })
            .map(|set| {
                let (back, forward) = settings.window();
                tracking_trails_url(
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
            .collect();
        spawn_local(async move {
            let mut trails = PaneTrails::default();
            for url in urls {
                match get_json::<TrailsResponse>(&url).await {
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
            if *self.trail_generation.get_value().get(plane) == generation {
                self.trails.update(|stored| *stored.get_mut(plane) = trails);
            }
        });
    }

    /// The time series the panel shows, for its mode and column.
    pub(super) fn load_series(self) {
        let state = self.series.get_untracked();
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let objects = self
            .selected_track
            .get_untracked()
            .map(|s| s.objects)
            .or_else(|| {
                self.tracking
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
        let url = match state.mode {
            SeriesMode::Track | SeriesMode::Lineage => {
                let tracks = if state.mode == SeriesMode::Track {
                    self.selected_track
                        .get_untracked()
                        .map(|s| vec![s.track_id])
                        .unwrap_or_default()
                } else {
                    let previous = self.selected_track.get_untracked();
                    let tracks = self
                        .track_lineage
                        .get_untracked()
                        .filter(|l| previous.as_ref().is_some_and(|s| s.track_id == l.root))
                        .map(|l| l.tracks.iter().map(|t| t.track_id).collect())
                        .unwrap_or_default();
                    tracks
                };
                if tracks.is_empty() {
                    self.series.update(|s| {
                        s.lines.clear();
                        s.band = None;
                    });
                    return;
                }
                tracking_series_url(&origin, &dataset, &objects, &tracks, &column)
            }
            SeriesMode::Population => {
                let Some(bounds) = *self
                    .last_plane_object_bounds
                    .get_value()
                    .get(OrthogonalPlane::Xy)
                else {
                    return;
                };
                let gate = self
                    .object_layers
                    .get_untracked()
                    .into_iter()
                    .find(|layer| {
                        layer.summary.name == objects
                            && layer.display_mode == ObjectDisplayMode::Gated
                    })
                    .and(self.gate_editor.get_untracked())
                    .filter(|editor| editor.object_name == objects)
                    .map(|editor| editor.gate);
                tracking_band_url(
                    &origin,
                    &dataset,
                    &objects,
                    &column,
                    self.timepoint.get_untracked(),
                    bounds,
                    gate.as_ref(),
                )
            }
        };
        self.series.update(|s| {
            s.loading = true;
            s.error = None;
            s.column = Some(column.clone());
        });
        let mode = state.mode;
        spawn_local(async move {
            let result = if mode == SeriesMode::Population {
                get_json::<BandResponse>(&url)
                    .await
                    .map(|band| (band.lines.clone(), Some(band)))
            } else {
                get_json::<Vec<TrackSeries>>(&url)
                    .await
                    .map(|lines| (lines, None))
            };
            self.series.update(|s| {
                if s.mode != mode {
                    return;
                }
                s.loading = false;
                match result {
                    Ok((lines, band)) => {
                        s.lines = lines;
                        s.band = band;
                    }
                    Err(message) => s.error = Some(message),
                }
            });
        });
    }

    /// Include or exclude every detection of the track the detection `id` belongs to.
    pub(super) fn review_whole_track(self, objects: String, id: u64, operation: ReviewOperation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let resolve = tracking_resolve_url(&origin, &dataset, &objects, id);
        spawn_local(async move {
            let Ok(resolved) = get_json::<Resolved>(&resolve).await else {
                self.fail("track lookup failed");
                return;
            };
            let url = tracking_track_url(&origin, &dataset, &objects, resolved.track_id);
            match get_json::<TrackDetail>(&url).await {
                Ok(detail) => {
                    let ids = detail.detections.iter().filter_map(|d| d.id).collect();
                    self.mutate_object_review(objects, ids, operation);
                }
                Err(message) => self.fail(format!("track {}: {message}", resolved.track_id)),
            }
        });
    }

    /// Scope the open gate to the current timepoint (`true`) or to every timepoint.
    pub(super) fn set_gate_frame_scope(self, current_frame: bool) {
        let t = self.timepoint.get_untracked();
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor
                    .gate
                    .all
                    .retain(|clause| !matches!(clause, GateClause::Frame { .. }));
                if current_frame {
                    editor.gate.all.push(GateClause::Frame {
                        frame: FrameGate { t },
                    });
                }
            }
        });
        self.request_gate_plot();
    }

    pub(super) fn add_track_gate(self, column: String, stat: String, min: f64, max: f64) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.gate.all.push(GateClause::Track {
                    track: TrackGate {
                        column,
                        stat,
                        min,
                        max,
                    },
                });
            }
        });
        self.request_gate_plot();
    }
}

fn default_series_column(session: Session, objects: &str) -> Option<String> {
    let layer = session
        .object_layers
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

fn scope_name(scope: TrackScope) -> &'static str {
    match scope {
        TrackScope::Track => "track",
        TrackScope::Ancestors => "track + ancestors",
        TrackScope::Descendants => "track + descendants",
        TrackScope::Lineage => "whole lineage",
    }
}

fn color_css(id: u64) -> String {
    let [r, g, b] = hashed_color(id);
    format!("rgb({r},{g},{b})")
}

/// The sidebar card of every tracking result: detections, trails, the selected track.
#[component]
pub fn TrackingControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move || !session.tracking.get().is_empty()>
            <div class="layer-block"><h3>"Tracking"</h3>
            {move || session.tracking.get().into_iter().map(|set| {
                let detections = set.detections.clone();
                let show_name = detections.clone();
                let visible = move || session.object_layers.get().iter().any(|l| l.summary.name == show_name && l.visible);
                let toggle_name = detections.clone();
                view! {
                    <div class="feature-card">
                        <div class="card-header">
                            <span class="card-title">{detections.clone()}</span>
                            <span class="layer-meta">{format!("{} tracks{}{}", set.tracks, if set.branching_tracks > 0 { format!(" · {} branching", set.branching_tracks) } else { String::new() }, set.linker.as_ref().map(|l| format!(" · {l}")).unwrap_or_default())}</span>
                        </div>
                        <div class="card-content">
                            <label><input type="checkbox" prop:checked=visible on:change=move |ev| {
                                let checked = event_target_checked(&ev);
                                session.object_layers.update(|layers| if let Some(v) = layers.iter_mut().find(|v| v.summary.name == toggle_name) { v.visible = checked });
                                session.feature_generation.update(|v| *v = v.wrapping_add(1));
                            }/>" Show detections (coloured by track)"</label>
                            {set.track_label.clone().map(|label| view! { <div class="hint">{format!("Track-coloured masks: label layer {label}")}</div> })}
                        </div>
                    </div>
                }
            }).collect_view()}
            <div class="hint">"Trails (2D and 3D), track stepping and the lineage and time-series panels are in the ribbon's Tracking tab."</div>
            <div class="feature-card">
                <div class="card-header"><span class="card-title">"Selected track"</span>
                    <Show when=move || session.selected_track.get().is_some()><button class="plain-button" title="Clear selection" on:click=move |_| session.clear_track()>"×"</button></Show>
                </div>
                <div class="card-content">
                    {move || match session.selected_track.get() {
                        None => view! { <div class="hint">"Click a detection or a label to select its track. [ and ] step through its frames; { and } go to its parent and child."</div> }.into_any(),
                        Some(selection) => {
                            let objects = selection.objects.clone();
                            let detail = selection.detail.clone();
                            let header = format!("Track {}", selection.track_id);
                            let info = detail.as_ref().map(|d| format!("frames {}–{} · {} detections · starts: {} · ends: {}",
                                d.t_start, d.t_end, d.detections.len(),
                                d.start_reason.map(|r| track_reason_name(r, true)).unwrap_or("?"),
                                d.end_reason.map(|r| track_reason_name(r, false)).unwrap_or("?")));
                            let here = move || {
                                let t = session.timepoint.get();
                                session.selected_track.get().and_then(|s| s.detail).map(|d| if d.detections.iter().any(|p| p.t == t) { format!("present at frame {t}") } else { format!("not present at frame {t}") }).unwrap_or_default()
                            };
                            let parents = detail.as_ref().map(|d| d.parents.clone()).unwrap_or_default();
                            let children = detail.as_ref().map(|d| d.children.clone()).unwrap_or_default();
                            let neighbour = move |edge: TrackEdge, objects: String| view! {
                                <button class="plain-button" style=format!("border-color:{}", color_css(edge.track)) on:click=move |_| session.select_track(objects.clone(), edge.track)>{format!("{} ({})", edge.track, link_kind_name(edge.kind))}</button>
                            };
                            let parent_objects = objects.clone();
                            let child_objects = objects.clone();
                            view! {
                                <div class="feature-inspection" style=format!("border-left:4px solid {}", color_css(selection.track_id))>{header}</div>
                                {info.map(|info| view! { <div class="hint">{info}</div> })}
                                <div class="hint">{here}</div>
                                <div class="row">
                                    <button class="plain-button" on:click=move |_| session.step_track(-1)>"◀ frame"</button>
                                    <button class="plain-button" on:click=move |_| session.step_track(1)>"frame ▶"</button>
                                </div>
                                {(!parents.is_empty()).then(|| view! { <div class="row wrap"><span>"Parents"</span>{parents.into_iter().map(|e| neighbour(e, parent_objects.clone())).collect_view()}</div> })}
                                {(!children.is_empty()).then(|| view! { <div class="row wrap"><span>"Children"</span>{children.into_iter().map(|e| neighbour(e, child_objects.clone())).collect_view()}</div> })}
                                <label class="compact-control">"Scope"<select on:change=move |ev| {
                                    let scope = match event_target_value(&ev).as_str() { "ancestors" => TrackScope::Ancestors, "descendants" => TrackScope::Descendants, "lineage" => TrackScope::Lineage, _ => TrackScope::Track };
                                    session.selected_track.update(|s| if let Some(s) = s { s.scope = scope });
                                    session.reload_trails();
                                }>
                                    {[(TrackScope::Track, "track"), (TrackScope::Ancestors, "ancestors"), (TrackScope::Descendants, "descendants"), (TrackScope::Lineage, "lineage")].into_iter().map(|(scope, value)| view! { <option value=value prop:selected=selection.scope == scope>{scope_name(scope)}</option> }).collect_view()}
                                </select></label>
                                <div class="row wrap">
                                    <button class="plain-button" on:click=move |_| session.set_pane_preset(PanePreset::TwoDLineage)>"Lineage pane"</button>
                                    <button class="plain-button" on:click=move |_| { session.series.update(|s| s.mode = SeriesMode::Track); session.load_series(); session.set_pane_preset(PanePreset::TwoDSeries) }>"Time series"</button>
                                </div>
                            }.into_any()
                        }
                    }}
                </div>
            </div>
            </div>
        </Show>
    }
}

/// Rows of the lineage tree: each track one row, in depth-first order from the roots, so
/// children sit just below their parent.
fn lineage_rows(lineage: &LineageResponse) -> Vec<LineageTrack> {
    let by_id: BTreeMap<u64, &LineageTrack> =
        lineage.tracks.iter().map(|t| (t.track_id, t)).collect();
    let mut roots: Vec<&LineageTrack> = lineage
        .tracks
        .iter()
        .filter(|t| t.parents.iter().all(|p| !by_id.contains_key(&p.track)))
        .collect();
    roots.sort_by_key(|t| (t.t_start, t.track_id));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    fn visit(
        id: u64,
        by_id: &BTreeMap<u64, &LineageTrack>,
        seen: &mut HashSet<u64>,
        out: &mut Vec<LineageTrack>,
    ) {
        if !seen.insert(id) {
            return;
        }
        let Some(track) = by_id.get(&id) else {
            return;
        };
        out.push((*track).clone());
        let mut children: Vec<&TrackEdge> = track.children.iter().collect();
        children.sort_by_key(|e| (by_id.get(&e.track).map(|t| t.t_start), e.track));
        for edge in children {
            visit(edge.track, by_id, seen, out);
        }
    }
    for root in roots {
        visit(root.track_id, &by_id, &mut seen, &mut out);
    }
    // Anything unreachable (cycles cannot occur; this is defensive) goes last.
    for track in &lineage.tracks {
        if !seen.contains(&track.track_id) {
            out.push(track.clone());
        }
    }
    out
}

/// The lineage pane: the selected track's lineage as bars over time, or an overview of the
/// field's branching lineages to pick from.
#[component]
pub fn LineagePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let min_branches = RwSignal::new(1usize);
    let bubbles_only = RwSignal::new(false);
    let bubble_frames = RwSignal::new(3u32);
    let load_overview = move || {
        let (Some(dataset), Some(set)) = (
            session.dataset.get_untracked(),
            session.tracking.get_untracked().first().cloned(),
        ) else {
            return;
        };
        let objects = session
            .selected_track
            .get_untracked()
            .map(|s| s.objects)
            .unwrap_or(set.detections);
        let url = tracking_overview_url(
            &session.origin.get_untracked(),
            &dataset,
            &objects,
            min_branches.get_untracked(),
            bubbles_only.get_untracked(),
            bubble_frames.get_untracked(),
        );
        spawn_local(async move {
            match get_json::<Vec<LineageComponent>>(&url).await {
                Ok(list) => session.lineage_overview.set(list),
                Err(message) => session.fail(format!("lineage overview: {message}")),
            }
        });
    };
    view! {
        <section class="pane lineage-pane">
            <header class="pane-header">
                <h3>"Lineage"</h3>
                <div class="row wrap">
                    <label class="compact-control">"Min branches"<input type="number" min="1" max="99" prop:value=move || min_branches.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { min_branches.set(v) }/></label>
                    <label title="Lineages with a split that rejoins within a few frames: usually a cell segmentation cut in two, not a division"><input type="checkbox" prop:checked=move || bubbles_only.get() on:change=move |ev| bubbles_only.set(event_target_checked(&ev))/>" Split–merge bubbles only"</label>
                    <label class="compact-control">"within"<input type="number" min="1" max="50" prop:value=move || bubble_frames.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { bubble_frames.set(v) }/>" frames"</label>
                    <button class="plain-button" on:click=move |_| load_overview()>"List lineages"</button>
                </div>
            </header>
            <div class="lineage-body">
                {move || {
                    let overview = session.lineage_overview.get();
                    (!overview.is_empty()).then(|| {
                        let objects = session.selected_track.get().map(|s| s.objects).or_else(|| session.tracking.get().first().map(|s| s.detections.clone())).unwrap_or_default();
                        view! {
                            <div class="lineage-overview">
                                {overview.into_iter().map(|component| {
                                    let objects = objects.clone();
                                    view! { <button class="plain-button" title=format!("frames {}–{}", component.t_start, component.t_end) on:click=move |_| session.select_track(objects.clone(), component.root)>
                                        {format!("{} · {} tracks · {} branch events{}", component.root, component.tracks, component.branch_events, if component.bubbles > 0 { format!(" · {} bubble{}", component.bubbles, if component.bubbles == 1 { "" } else { "s" }) } else { String::new() })}
                                    </button> }
                                }).collect_view()}
                            </div>
                        }
                    })
                }}
                {move || {
                    let Some(lineage) = session.track_lineage.get() else {
                        return view! { <div class="hint">"Select a track, or list the field's lineages."</div> }.into_any();
                    };
                    let selected = session.selected_track.get().map(|s| s.track_id);
                    let objects = session.selected_track.get().map(|s| s.objects).unwrap_or_default();
                    let rows = lineage_rows(&lineage);
                    let t0 = rows.iter().map(|t| t.t_start).min().unwrap_or(0);
                    let t1 = rows.iter().map(|t| t.t_end).max().unwrap_or(0).max(t0);
                    let span = f64::from(t1 - t0 + 1);
                    let width = 600.0;
                    let left = 70.0;
                    let x = move |t: f64| left + (t - f64::from(t0)) / span * (width - left - 10.0);
                    let row_height = 16.0;
                    let height = 30.0 + rows.len() as f64 * row_height;
                    let row_of: BTreeMap<u64, usize> = rows.iter().enumerate().map(|(i, t)| (t.track_id, i)).collect();
                    let y = move |row: usize| 20.0 + row as f64 * row_height + row_height * 0.5;
                    let connectors = rows.iter().flat_map(|track| {
                        let row_of = row_of.clone();
                        track.parents.iter().filter_map(move |edge| {
                            let parent_row = *row_of.get(&edge.track)?;
                            let child_row = *row_of.get(&track.track_id)?;
                            Some((parent_row, child_row, edge.kind, track.t_start))
                        }).collect::<Vec<_>>()
                    }).map(|(parent_row, child_row, kind, t_child)| {
                        let parent_end = x(f64::from(t_child));
                        let class = match kind { 1 => "lineage-link divide", 2 => "lineage-link merge", 3 => "lineage-link gap", _ => "lineage-link" };
                        view! { <path class=class d=format!("M {} {} C {} {}, {} {}, {} {}", parent_end - 6.0, y(parent_row), parent_end, y(parent_row), parent_end - 6.0, y(child_row), parent_end, y(child_row))/> }
                    }).collect_view();
                    let bars = rows.iter().enumerate().map(|(row, track)| {
                        let id = track.track_id;
                        let objects = objects.clone();
                        let (start, end) = (x(f64::from(track.t_start)), x(f64::from(track.t_end) + 1.0));
                        let reasons = format!("track {id}: frames {}–{}, {} detections · starts: {} · ends: {}", track.t_start, track.t_end, track.detections,
                            track.start_reason.map(|r| track_reason_name(r, true)).unwrap_or("?"),
                            track.end_reason.map(|r| track_reason_name(r, false)).unwrap_or("?"));
                        let (t_start, t_end) = (track.t_start, track.t_end);
                        view! {
                            <g class="lineage-bar" class:selected=selected == Some(id) on:click=move |ev: web_sys::MouseEvent| {
                                let t = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).and_then(|el| el.closest("svg").ok().flatten()).map(|svg| {
                                    let rect = svg.get_bounding_client_rect();
                                    let fraction = (f64::from(ev.client_x()) - rect.left()) / rect.width() * width;
                                    (f64::from(t0) + (fraction - left) / (width - left - 10.0) * span).floor()
                                }).unwrap_or(f64::from(t_start));
                                session.select_track(objects.clone(), id);
                                session.set_timepoint((t.max(f64::from(t_start)) as u32).min(t_end));
                            }>
                                <title>{reasons}</title>
                                <text x="4" y=y(row) + 4.0 class="lineage-label">{id.to_string()}</text>
                                <rect x=start y=y(row) - 5.0 width=(end - start).max(2.0) height="10" rx="3" style=format!("fill:{}", color_css(id))/>
                            </g>
                        }
                    }).collect_view();
                    let now = move || x(f64::from(session.timepoint.get()) + 0.5);
                    view! {
                        <div class="lineage-tree">
                            {lineage.truncated.then(|| view! { <div class="hint">"Large lineage: showing the first 2,000 tracks."</div> })}
                            <svg viewBox=format!("0 0 {width} {height}") preserveAspectRatio="xMinYMin meet">
                                <text x=left y="12" class="lineage-axis">{format!("frame {t0}")}</text>
                                <text x=width - 10.0 y="12" text-anchor="end" class="lineage-axis">{format!("frame {t1}")}</text>
                                {connectors}
                                {bars}
                                <line class="lineage-now" x1=now y1="16" x2=now y2=height/>
                            </svg>
                        </div>
                    }.into_any()
                }}
            </div>
        </section>
    }
}

/// The time-series pane: a measurement over time for the selected track, its lineage, or the
/// population in view.
#[component]
pub fn TimeSeriesPanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let columns = move || {
        let objects = session
            .selected_track
            .get()
            .map(|s| s.objects)
            .or_else(|| session.tracking.get().first().map(|s| s.detections.clone()));
        session
            .object_layers
            .get()
            .into_iter()
            .find(|l| Some(&l.summary.name) == objects.as_ref())
            .map(|l| {
                l.summary
                    .columns
                    .into_iter()
                    .filter(|c| c.numeric)
                    .map(|c| c.name)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let export = move |_| {
        let series = session.series.get_untracked();
        let mut csv = String::from("track_id,t,elapsed_seconds,value\n");
        for line in &series.lines {
            for p in &line.points {
                csv.push_str(&format!(
                    "{},{},{},{}\n",
                    line.track_id,
                    p.t,
                    p.elapsed.map(|v| v.to_string()).unwrap_or_default(),
                    p.value.map(|v| v.to_string()).unwrap_or_default()
                ));
            }
        }
        if let Err(message) = download_bytes(
            csv.as_bytes(),
            &format!(
                "{}-time-series.csv",
                series.column.unwrap_or_else(|| "value".into())
            ),
        ) {
            session.fail(message);
        }
    };
    view! {
           <section class="pane series-pane">
               <header class="pane-header">
                   <h3>"Over time"</h3>
                   <div class="row wrap">
                       <label class="compact-control">"Show"<select on:change=move |ev| {
                           let mode = match event_target_value(&ev).as_str() { "lineage" => SeriesMode::Lineage, "population" => SeriesMode::Population, _ => SeriesMode::Track };
                           session.series.update(|s| s.mode = mode);
                           session.load_series();
                       }>
                           <option value="track" prop:selected=move || session.series.get().mode == SeriesMode::Track>"selected track"</option>
                           <option value="lineage" prop:selected=move || session.series.get().mode == SeriesMode::Lineage>"selected lineage"</option>
                           <option value="population" prop:selected=move || session.series.get().mode == SeriesMode::Population>"tracks in view (gate if shown)"</option>
                       </select></label>
                       <label class="compact-control">"Column"<select on:change=move |ev| { let v = event_target_value(&ev); session.series.update(|s| s.column = Some(v)); session.load_series(); }>
                           {move || { let current = session.series.get().column; columns().into_iter().map(|c| view! { <option value=c.clone() prop:selected=current.as_ref() == Some(&c)>{c.clone()}</option> }).collect_view() }}
                       </select></label>
                       <button class="plain-button" on:click=move |_| session.load_series()>"Refresh"</button>
                       <button class="plain-button" on:click=export>"Export CSV"</button>
                   </div>
               </header>
               {move || {
                   let state = session.series.get();
                   if let Some(error) = state.error.clone() {
                       return view! { <div class="error">{error}</div> }.into_any();
                   }
                   if state.lines.is_empty() && state.band.is_none() {
                       return view! { <div class="hint">{if state.loading { "Loading…" } else { "Select a track, or show the tracks in view." }}</div> }.into_any();
                   }
                   let elapsed = state.lines.iter().flat_map(|l| &l.points).all(|p| p.elapsed.is_some());
                   let time_of = move |p: &SeriesPoint| if elapsed { p.elapsed.unwrap_or(0.0) } else { f64::from(p.t) };
                   let mut xs: Vec<f64> = state.lines.iter().flat_map(|l| l.points.iter().map(time_of)).collect();
                   let mut ys: Vec<f64> = state.lines.iter().flat_map(|l| l.points.iter().filter_map(|p| p.value)).collect();
                   // Band bins are by timepoint; plot them on the lines' time axis.
                   let time_of_t: BTreeMap<u32, f64> = state.lines.iter().flat_map(|l| &l.points).map(|p| (p.t, time_of(p))).collect();
                   let band_time = move |t: u32| if elapsed { time_of_t.get(&t).copied() } else { Some(f64::from(t)) };
                   if let Some(band) = &state.band {
                       xs.extend(band.bins.iter().filter_map(|b| band_time(b.t)));
                       ys.extend(band.bins.iter().flat_map(|b| [b.p10, b.p90]));
                   }
                   let (x0, x1) = xs.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
                   let (y0, y1) = ys.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
                   let (x0, x1) = if x1 > x0 { (x0, x1) } else { (x0 - 1.0, x0 + 1.0) };
                   let (y0, y1) = if y1 > y0 { (y0, y1) } else { (y0 - 1.0, y0 + 1.0) };
                   let px = move |v: f64| 50.0 + (v - x0) / (x1 - x0) * 540.0;
                   let py = move |v: f64| 270.0 - (v - y0) / (y1 - y0) * 250.0;
                   let selected = session.selected_track.get();
                   let objects = selected.as_ref().map(|s| s.objects.clone()).or_else(|| session.tracking.get().first().map(|s| s.detections.clone())).unwrap_or_default();
                   let thin = state.mode == SeriesMode::Population;
                   let band = state.band.as_ref().map(|band| {
                       let bins: Vec<(f64, &BandBin)> = band.bins.iter().filter_map(|b| band_time(b.t).map(|x| (x, b))).collect();
                       let upper: Vec<String> = bins.iter().map(|(x, b)| format!("{},{}", px(*x), py(b.p90))).collect();
                       let lower: Vec<String> = bins.iter().rev().map(|(x, b)| format!("{},{}", px(*x), py(b.p10))).collect();
                       let median: Vec<String> = bins.iter().map(|(x, b)| format!("{},{}", px(*x), py(b.p50))).collect();
                       view! { <polygon class="series-band" points=format!("{} {}", upper.join(" "), lower.join(" "))/><polyline class="series-median" points=median.join(" ")/> }
                   });
                   let lines = state.lines.iter().map(|line| {
                       let points: Vec<String> = line.points.iter().filter_map(|p| p.value.map(|v| format!("{},{}", px(time_of(p)), py(v)))).collect();
                       let id = line.track_id;
                       let dots = line.points.iter().filter_map(|p| p.value.map(|v| (p.t, time_of(p), v))).map(|(t, time, v)| {
                           let objects = objects.clone();
                           view! { <circle cx=px(time) cy=py(v) r=if thin { "1.5" } else { "3" } style=format!("fill:{}", color_css(id)) on:click=move |_| { session.select_track(objects.clone(), id); session.set_timepoint(t) }><title>{format!("track {id} · frame {t} · {v}")}</title></circle> }
                       }).collect_view();
                       view! { <polyline class="series-line" class:thin=thin points=points.join(" ") style=format!("stroke:{}", color_css(id))/>{dots} }
                   }).collect_view();
                   let now = {
                       let t = session.timepoint.get();
                       let at = state.lines.iter().flat_map(|l| &l.points).find(|p| p.t == t).map(time_of).unwrap_or(f64::from(t));
                       px(at)
                   };
                   let unit = if elapsed { "s" } else { "frame" };
                   view! {
                       <div class="series-plot">
    <svg viewBox="0 0 600 300" preserveAspectRatio="xMidYMid meet">
                               <line class="series-axis" x1="50" y1="270" x2="590" y2="270"/>
                               <line class="series-axis" x1="50" y1="20" x2="50" y2="270"/>
                               <text x="52" y="290" class="series-tick">{format!("{x0:.0} {unit}")}</text>
                               <text x="590" y="290" text-anchor="end" class="series-tick">{format!("{x1:.0} {unit}")}</text>
                               <text x="46" y="24" text-anchor="end" class="series-tick">{format!("{y1:.3}")}</text>
                               <text x="46" y="270" text-anchor="end" class="series-tick">{format!("{y0:.3}")}</text>
                               {band}
                               {lines}
                               <line class="series-now" x1=now y1="20" x2=now y2="270"/>
                           </svg>
                           {state.band.as_ref().map(|b| view! { <div class="hint">{format!("{} tracks in view · band: 10th–90th percentile, line: median", b.tracks)}</div> })}
                       </div>
                   }.into_any()
               }}
           </section>
       }
}

/// The gate's time and track scope, for a timed or tracked table.
#[component]
pub fn GateScopeControls(object_name: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let timed = {
        let name = object_name.clone();
        move || {
            session
                .object_layers
                .get()
                .iter()
                .any(|l| l.summary.name == name && l.summary.timepoints.is_some())
        }
    };
    let tracked = {
        let name = object_name.clone();
        move || session.tracking.get().iter().any(|s| s.detections == name)
    };
    let frame_scoped = move || {
        session.gate_editor.get().is_some_and(|e| {
            e.gate
                .all
                .iter()
                .any(|c| matches!(c, GateClause::Frame { .. }))
        })
    };
    let columns = {
        let name = object_name.clone();
        move || {
            session
                .object_layers
                .get()
                .into_iter()
                .find(|l| l.summary.name == name)
                .map(|l| {
                    l.summary
                        .columns
                        .into_iter()
                        .filter(|c| c.numeric)
                        .map(|c| c.name)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        }
    };
    let column = RwSignal::new(String::new());
    let stat = RwSignal::new("delta".to_string());
    let min = RwSignal::new(0.0f64);
    let max = RwSignal::new(1.0f64);
    view! {
        <Show when=timed>
            <div class="gate-controls">
                <label>"Scope"<select on:change=move |ev| session.set_gate_frame_scope(event_target_value(&ev) == "frame")>
                    <option value="all" prop:selected=move || !frame_scoped()>"all frames"</option>
                    <option value="frame" prop:selected=frame_scoped>"current frame"</option>
                </select></label>
            </div>
        </Show>
        <Show when=tracked>
            <details class="gate-track"><summary>"Add a track-level gate"</summary>
                <div class="gate-controls">
                    <label>"Column"<select on:change=move |ev| column.set(event_target_value(&ev))>
                        <option value="">"—"</option>
                        {let columns = columns.clone(); move || columns().into_iter().map(|c| view! { <option value=c.clone()>{c.clone()}</option> }).collect_view()}
                    </select></label>
                    <label>"Statistic"<select on:change=move |ev| stat.set(event_target_value(&ev))>
                        {["delta", "mean", "min", "max", "first", "last", "length"].into_iter().map(|s| view! { <option value=s prop:selected=s == "delta">{s}</option> }).collect_view()}
                    </select></label>
                    <label>"From"<input type="number" step="any" prop:value=move || min.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { min.set(v) }/></label>
                    <label>"to"<input type="number" step="any" prop:value=move || max.get().to_string() on:change=move |ev| if let Ok(v) = event_target_value(&ev).parse() { max.set(v) }/></label>
                    <button class="plain-button" disabled=move || column.get().is_empty() && stat.get() != "length" on:click=move |_| session.add_track_gate(column.get_untracked(), stat.get_untracked(), min.get_untracked(), max.get_untracked())>"Add"</button>
                </div>
                <div class="hint">"Keeps every detection of the tracks whose statistic falls in the range — e.g. delta = response over the track's lifetime."</div>
            </details>
        </Show>
    }
}
