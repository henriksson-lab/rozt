//! Cell tracking results: the lineage index behind track selection, trails, the lineage panel,
//! time series and track-level gates (`LINEAGE_PLAN.md`, items 7–11).
//!
//! A tracker publishes three tables beside its labels (Blockflow's `plate-timelapse-tracking`
//! writes them): **detections** (one row per cell per timepoint, with its track), **tracks**
//! (one row per maximal unbranched chain) and **links** (one row per graph edge, with a kind:
//! continue, divide, merge, gap). Discovery recognises them by the `tracking` extension the
//! tracker writes into each table's metadata, or for older outputs by an exact
//! `tracking/<layer>/tracking-summary.json` next to them — never by guessing from column names.
//!
//! The index is built once per dataset discovery. Everything here is pure data: no file IO, no
//! locks; [`crate::feature_store`] owns loading and caching.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use ngff_label_map::TrackingIdentityState;
use serde::{Deserialize, Serialize};

/// Link kinds as the tracker encodes them in the links table's `kind` column. The server passes
/// kinds through as numbers; the names are for readers and tests.
#[allow(dead_code)]
pub const KIND_CONTINUE: u8 = 0;
#[allow(dead_code)]
pub const KIND_DIVIDE: u8 = 1;
#[allow(dead_code)]
pub const KIND_MERGE: u8 = 2;
#[allow(dead_code)]
pub const KIND_GAP: u8 = 3;

/// The declared tracking role of a table, from its `tracking` extension.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct TrackingExtension {
    pub version: u32,
    pub role: String,
    #[serde(default)]
    pub track_column: Option<String>,
    #[serde(default)]
    pub time_column: Option<String>,
    #[serde(default)]
    pub elapsed_column: Option<String>,
    #[serde(default)]
    pub tracks: Option<String>,
    #[serde(default)]
    pub links: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub track_label: Option<String>,
    #[serde(default)]
    pub detections: Option<String>,
    /// Tracks table only: display name per track id (e.g. cell names of a hand-annotated
    /// lineage). Native tables hold numbers only, so names ride in the extension.
    #[serde(default)]
    pub names: BTreeMap<String, String>,
}

/// One edge between two tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackEdge {
    pub track: u64,
    pub kind: u8,
}

/// One track: its detections in time order and its neighbours in the lineage graph.
#[derive(Clone, Debug, Default)]
pub struct TrackNode {
    /// Rows of the detections table, ordered by time.
    pub rows: Vec<usize>,
    pub t_start: u32,
    pub t_end: u32,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
}

/// Everything the viewer knows about one tracking result.
#[derive(Clone, Debug)]
pub struct TrackingSet {
    /// Content generation of detection-to-track assignments and temporal links.
    pub generation: u64,
    pub detections: String,
    pub track_column: String,
    pub time_column: Option<String>,
    pub elapsed_column: Option<String>,
    pub label: Option<String>,
    pub track_label: Option<String>,
    pub linker: Option<String>,
    /// Per-timepoint stage drift `[dy, dx]` in level-0 voxels, from the tracking summary.
    pub drift_voxels: Option<Vec<[f64; 2]>>,
    pub tracks: BTreeMap<u64, TrackNode>,
    /// Track of every detections-table row.
    pub track_of_row: Vec<u64>,
    /// Stable representative of each connected lineage component (the smallest current track id).
    pub lineage_of_track: BTreeMap<u64, u64>,
    /// Timepoint of every detections-table row.
    pub time_of_row: Vec<u32>,
    /// Display names by track id, from the tracks table's `tracking.names`; usually empty.
    pub names: BTreeMap<u64, String>,
}

/// Inputs to [`TrackingSet::build`], borrowed from the loaded tables.
pub struct TrackingInput<'a> {
    pub detections: String,
    pub track_column: String,
    pub time_column: Option<String>,
    pub elapsed_column: Option<String>,
    pub label: Option<String>,
    pub track_label: Option<String>,
    pub linker: Option<String>,
    pub drift_voxels: Option<Vec<[f64; 2]>>,
    /// Detection id of every row.
    pub ids: &'a [u64],
    /// Track id of every row (as stored: numeric).
    pub track_ids: &'a [f64],
    /// Timepoint of every row.
    pub times: &'a [u32],
    /// Links as `(from detection, to detection, kind)`.
    pub links: Vec<(u64, u64, u8)>,
    /// Per track: `(start_reason, end_reason)`, when a tracks table supplies them.
    pub reasons: HashMap<u64, (u8, u8)>,
}

impl TrackingSet {
    pub fn build(input: TrackingInput<'_>) -> Result<Self, String> {
        let rows = input.ids.len();
        if input.track_ids.len() != rows || input.times.len() != rows {
            return Err("tracking columns disagree on the number of rows".into());
        }
        let mut track_of_row = Vec::with_capacity(rows);
        for value in input.track_ids {
            if !value.is_finite() || *value < 0.0 {
                return Err("track column holds a value that is not a track id".into());
            }
            track_of_row.push(*value as u64);
        }
        let row_of_id: HashMap<u64, usize> = input
            .ids
            .iter()
            .enumerate()
            .map(|(row, id)| (*id, row))
            .collect();
        let mut tracks: BTreeMap<u64, TrackNode> = BTreeMap::new();
        for (row, &track) in track_of_row.iter().enumerate() {
            tracks.entry(track).or_default().rows.push(row);
        }
        for node in tracks.values_mut() {
            node.rows
                .sort_by_key(|&row| (input.times[row], input.ids[row]));
            node.t_start = input.times[node.rows[0]];
            node.t_end = input.times[*node.rows.last().expect("a track has a row")];
        }
        let mut generation = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |value: u64| {
            generation = (generation ^ value).wrapping_mul(0x100_0000_01b3);
        };
        for ((&id, &track), &time) in input.ids.iter().zip(&track_of_row).zip(input.times) {
            mix(id);
            mix(track);
            mix(u64::from(time));
        }
        for &(from, to, kind) in &input.links {
            mix(from);
            mix(to);
            mix(u64::from(kind));
        }
        let mut seen = BTreeSet::new();
        for (from, to, kind) in input.links {
            let (Some(&a), Some(&b)) = (row_of_id.get(&from), row_of_id.get(&to)) else {
                continue;
            };
            let (ta, tb) = (track_of_row[a], track_of_row[b]);
            if ta == tb || !seen.insert((ta, tb)) {
                continue;
            }
            if let Some(node) = tracks.get_mut(&tb) {
                node.parents.push(TrackEdge { track: ta, kind });
            }
            if let Some(node) = tracks.get_mut(&ta) {
                node.children.push(TrackEdge { track: tb, kind });
            }
        }
        for (track, node) in &mut tracks {
            node.parents.sort();
            node.children.sort();
            if let Some(&(start, end)) = input.reasons.get(track) {
                node.start_reason = Some(start);
                node.end_reason = Some(end);
            }
        }
        let mut lineage_of_track = BTreeMap::new();
        for &seed in tracks.keys() {
            if lineage_of_track.contains_key(&seed) {
                continue;
            }
            let mut component = BTreeSet::new();
            let mut pending = vec![seed];
            while let Some(track) = pending.pop() {
                if !component.insert(track) {
                    continue;
                }
                if let Some(node) = tracks.get(&track) {
                    pending.extend(node.parents.iter().map(|edge| edge.track));
                    pending.extend(node.children.iter().map(|edge| edge.track));
                }
            }
            let lineage = *component
                .iter()
                .next()
                .expect("component contains its seed");
            lineage_of_track.extend(component.into_iter().map(|track| (track, lineage)));
        }
        Ok(Self {
            generation,
            detections: input.detections,
            track_column: input.track_column,
            time_column: input.time_column,
            elapsed_column: input.elapsed_column,
            label: input.label,
            track_label: input.track_label,
            linker: input.linker,
            drift_voxels: input.drift_voxels,
            tracks,
            track_of_row,
            lineage_of_track,
            time_of_row: input.times.to_vec(),
            names: BTreeMap::new(),
        })
    }

    /// Apply the canonical durable assignments and links from the revisioned tracking editor.
    /// Table coordinates and measurements remain immutable; only identity topology is rebuilt.
    pub fn apply_identity_state(
        &mut self,
        detection_ids: &[u64],
        state: &TrackingIdentityState,
    ) -> Result<(), String> {
        let reasons = self
            .tracks
            .iter()
            .map(|(track, node)| (*track, (node.start_reason, node.end_reason)))
            .collect::<BTreeMap<_, _>>();
        let row_of_id = detection_ids
            .iter()
            .enumerate()
            .map(|(row, id)| (*id, row))
            .collect::<HashMap<_, _>>();
        let mut track_of_row = Vec::with_capacity(detection_ids.len());
        for (row, id) in detection_ids.iter().enumerate() {
            let key = ngff_label_map::ScopedId::at_time(self.time_of_row[row], *id);
            track_of_row.push(
                *state
                    .track_of_detection
                    .get(&key)
                    .ok_or_else(|| format!("tracking identity state omits detection {id}"))?,
            );
        }
        let mut tracks: BTreeMap<u64, TrackNode> = BTreeMap::new();
        for (row, &track) in track_of_row.iter().enumerate() {
            tracks.entry(track).or_default().rows.push(row);
        }
        for node in tracks.values_mut() {
            node.rows
                .sort_by_key(|&row| (self.time_of_row[row], detection_ids[row]));
            node.t_start = self.time_of_row[node.rows[0]];
            node.t_end = self.time_of_row[*node.rows.last().expect("track has rows")];
        }
        let mut seen = BTreeSet::new();
        for ((from, to), &kind) in &state.links {
            let (Some(&a), Some(&b)) = (row_of_id.get(&from.local_id), row_of_id.get(&to.local_id))
            else {
                return Err("tracking identity state links an unknown detection".into());
            };
            let (ta, tb) = (track_of_row[a], track_of_row[b]);
            if ta != tb && seen.insert((ta, tb)) {
                tracks
                    .get_mut(&ta)
                    .expect("assigned track exists")
                    .children
                    .push(TrackEdge { track: tb, kind });
                tracks
                    .get_mut(&tb)
                    .expect("assigned track exists")
                    .parents
                    .push(TrackEdge { track: ta, kind });
            }
        }
        for node in tracks.values_mut() {
            node.parents.sort();
            node.children.sort();
        }
        for (track, node) in &mut tracks {
            if let Some((start, end)) = reasons.get(track) {
                node.start_reason = *start;
                node.end_reason = *end;
            }
        }
        if tracks
            .keys()
            .any(|track| !state.lineage_of_track.contains_key(track))
        {
            return Err("tracking identity state omits a lineage assignment".into());
        }
        let mut generation = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            generation = (generation ^ value).wrapping_mul(0x100_0000_01b3);
        };
        mix(state.revision);
        for (detection, track) in &state.track_of_detection {
            mix(detection.local_id);
            mix(u64::from(detection.timepoint.unwrap_or(u32::MAX)));
            mix(*track);
        }
        for (track, lineage) in &state.lineage_of_track {
            mix(*track);
            mix(*lineage);
        }
        for ((from, to), kind) in &state.links {
            mix(from.local_id);
            mix(to.local_id);
            mix(u64::from(*kind));
        }
        self.generation = generation;
        self.track_of_row = track_of_row;
        self.tracks = tracks;
        self.lineage_of_track = state.lineage_of_track.clone();
        Ok(())
    }

    pub fn summary(&self) -> TrackingSummary {
        let branching = self
            .tracks
            .values()
            .filter(|node| node.children.len() > 1 || node.parents.len() > 1)
            .count();
        TrackingSummary {
            detections: self.detections.clone(),
            label: self.label.clone(),
            track_label: self.track_label.clone(),
            track_column: self.track_column.clone(),
            time_column: self.time_column.clone(),
            elapsed_column: self.elapsed_column.clone(),
            linker: self.linker.clone(),
            tracks: self.tracks.len(),
            branching_tracks: branching,
            has_drift: self.drift_voxels.is_some(),
        }
    }

    /// The track a detections-table row belongs to.
    pub fn track_of(&self, row: usize) -> Option<u64> {
        self.track_of_row.get(row).copied()
    }

    pub fn lineage_of(&self, track: u64) -> Option<u64> {
        self.lineage_of_track.get(&track).copied()
    }

    /// The connected lineage around `track`: ancestors up to `up` generations and descendants
    /// down to `down` (`None` = unlimited), at most `cap` tracks, in a deterministic order
    /// (breadth first, then track id).
    pub fn lineage(
        &self,
        track: u64,
        up: Option<u32>,
        down: Option<u32>,
        cap: usize,
    ) -> LineageResponse {
        let mut out: BTreeMap<u64, i32> = BTreeMap::new();
        let mut truncated = false;
        if !self.tracks.contains_key(&track) {
            return LineageResponse {
                lineage_id: track,
                root: track,
                tracks: Vec::new(),
                truncated: false,
            };
        }
        // Generation relative to `track`: negative up, positive down. Every reachable track in
        // the component is visited when both limits are `None`.
        let mut queue = VecDeque::from([(track, 0i32)]);
        out.insert(track, 0);
        while let Some((current, generation)) = queue.pop_front() {
            let node = &self.tracks[&current];
            let mut neighbours: Vec<(u64, i32)> = Vec::new();
            if up.is_none_or(|limit| generation > -(limit as i32)) {
                neighbours.extend(node.parents.iter().map(|edge| (edge.track, generation - 1)));
            }
            if down.is_none_or(|limit| generation < limit as i32) {
                neighbours.extend(
                    node.children
                        .iter()
                        .map(|edge| (edge.track, generation + 1)),
                );
            }
            // A whole-component request also follows siblings and co-parents.
            if up.is_none() && down.is_none() {
                for edge in &node.parents {
                    neighbours.extend(
                        self.tracks[&edge.track]
                            .children
                            .iter()
                            .map(|e| (e.track, generation)),
                    );
                }
                for edge in &node.children {
                    neighbours.extend(
                        self.tracks[&edge.track]
                            .parents
                            .iter()
                            .map(|e| (e.track, generation)),
                    );
                }
            }
            for (next, next_generation) in neighbours {
                if out.contains_key(&next) || !self.tracks.contains_key(&next) {
                    continue;
                }
                if out.len() >= cap {
                    truncated = true;
                    break;
                }
                out.insert(next, next_generation);
                queue.push_back((next, next_generation));
            }
        }
        let tracks = out
            .into_iter()
            .map(|(id, generation)| self.lineage_track(id, generation))
            .collect();
        LineageResponse {
            lineage_id: self.lineage_of(track).unwrap_or(track),
            root: track,
            tracks,
            truncated,
        }
    }

    fn lineage_track(&self, id: u64, generation: i32) -> LineageTrack {
        let node = &self.tracks[&id];
        LineageTrack {
            track_id: id,
            generation,
            t_start: node.t_start,
            t_end: node.t_end,
            detections: node.rows.len(),
            parents: node.parents.clone(),
            children: node.children.clone(),
            start_reason: node.start_reason,
            end_reason: node.end_reason,
            name: self.names.get(&id).cloned(),
        }
    }

    /// Every connected lineage with at least `min_branch_events` divisions or merges, largest
    /// first. `bubbles_only` keeps lineages containing a split that rejoins within
    /// `bubble_frames` timepoints — the signature of a segmentation split, not a division.
    pub fn overview(
        &self,
        min_branch_events: usize,
        bubbles_only: bool,
        bubble_frames: u32,
        limit: usize,
    ) -> Vec<LineageComponent> {
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut components = Vec::new();
        for &start in self.tracks.keys() {
            if seen.contains(&start) {
                continue;
            }
            let lineage = self.lineage(start, None, None, usize::MAX);
            let ids: Vec<u64> = lineage.tracks.iter().map(|t| t.track_id).collect();
            seen.extend(ids.iter().copied());
            let branch_events = lineage
                .tracks
                .iter()
                .filter(|t| t.children.len() > 1)
                .count()
                + lineage
                    .tracks
                    .iter()
                    .filter(|t| t.parents.len() > 1)
                    .count();
            if branch_events < min_branch_events.max(1) {
                continue;
            }
            let bubbles = self.bubble_count(&ids, bubble_frames);
            if bubbles_only && bubbles == 0 {
                continue;
            }
            let root = *ids
                .iter()
                .min_by_key(|id| (self.tracks[id].t_start, **id))
                .expect("non-empty");
            components.push(LineageComponent {
                root,
                root_name: self.names.get(&root).cloned(),
                tracks: ids.len(),
                branch_events,
                division_events: lineage
                    .tracks
                    .iter()
                    .filter(|track| track.children.len() > 1)
                    .count(),
                bubbles,
                t_start: lineage.tracks.iter().map(|t| t.t_start).min().unwrap_or(0),
                t_end: lineage.tracks.iter().map(|t| t.t_end).max().unwrap_or(0),
                annotated_divisions: 0,
                both: 0,
                one: 0,
                neither: 0,
                uncertain: 0,
                properties: BTreeMap::new(),
            });
        }
        components.sort_by(|a, b| b.tracks.cmp(&a.tracks).then(a.root.cmp(&b.root)));
        components.truncate(limit);
        components
    }

    /// Splits in `ids` whose two branches meet again (at a merge) within `frames` timepoints.
    fn bubble_count(&self, ids: &[u64], frames: u32) -> usize {
        let mut count = 0;
        for id in ids {
            let node = &self.tracks[id];
            if node.children.len() < 2 {
                continue;
            }
            let reach = |start: u64| -> BTreeSet<u64> {
                let mut found = BTreeSet::from([start]);
                let mut frontier = vec![start];
                while let Some(track) = frontier.pop() {
                    for edge in &self.tracks[&track].children {
                        let child = &self.tracks[&edge.track];
                        if child.t_start <= node.t_end + frames && found.insert(edge.track) {
                            frontier.push(edge.track);
                        }
                    }
                }
                found
            };
            let a = reach(node.children[0].track);
            let b = reach(node.children[1].track);
            if a.intersection(&b).next().is_some() {
                count += 1;
            }
        }
        count
    }

    /// Per-track statistic of one numeric column, over each track's rows: the value of every
    /// row of a track is the track's statistic. Non-finite values are skipped; a track with
    /// none gets NaN.
    pub fn track_statistic(&self, values: &[f64], stat: TrackStat) -> Vec<f64> {
        let mut per_row = vec![f64::NAN; values.len()];
        for node in self.tracks.values() {
            let finite: Vec<f64> = node
                .rows
                .iter()
                .map(|&row| values[row])
                .filter(|v| v.is_finite())
                .collect();
            let value = match (stat, finite.as_slice()) {
                (_, []) => f64::NAN,
                (TrackStat::Mean, v) => v.iter().sum::<f64>() / v.len() as f64,
                (TrackStat::Min, v) => v.iter().copied().fold(f64::INFINITY, f64::min),
                (TrackStat::Max, v) => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                (TrackStat::First, v) => v[0],
                (TrackStat::Last, v) => v[v.len() - 1],
                (TrackStat::Delta, v) => v[v.len() - 1] - v[0],
                (TrackStat::Length, _) => node.rows.len() as f64,
            };
            for &row in &node.rows {
                per_row[row] = value;
            }
        }
        per_row
    }
}

/// Statistic of a track-level gate.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TrackStat {
    Mean,
    Min,
    Max,
    First,
    Last,
    /// Last minus first: the response over the track's lifetime.
    Delta,
    /// Number of detections; the column is ignored.
    Length,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingSummary {
    pub detections: String,
    pub label: Option<String>,
    pub track_label: Option<String>,
    pub track_column: String,
    pub time_column: Option<String>,
    pub elapsed_column: Option<String>,
    pub linker: Option<String>,
    pub tracks: usize,
    pub branching_tracks: usize,
    pub has_drift: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageTrack {
    pub track_id: u64,
    /// Generations from the requested track: negative for ancestors.
    pub generation: i32,
    pub t_start: u32,
    pub t_end: u32,
    pub detections: usize,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageResponse {
    /// Canonical identity of the connected component. `root` is merely the requested track.
    pub lineage_id: u64,
    pub root: u64,
    pub tracks: Vec<LineageTrack>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageComponent {
    /// The earliest track of the component (ties: smallest id).
    pub root: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_name: Option<String>,
    pub tracks: usize,
    pub branch_events: usize,
    pub division_events: usize,
    pub bubbles: usize,
    pub t_start: u32,
    pub t_end: u32,
    /// User classifications are sparse and kept outside the immutable tracking table.
    pub annotated_divisions: usize,
    pub both: usize,
    pub one: usize,
    pub neither: usize,
    pub uncertain: usize,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, newvolim_protocol::LineagePropertyValue>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectionPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub t: u32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDetail {
    pub track_id: u64,
    pub t_start: u32,
    pub t_end: u32,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub detections: Vec<DetectionPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    pub id: u64,
    pub row: usize,
    pub track_id: u64,
    pub t: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailSegment {
    pub track: u64,
    /// `None` for the track's own path; a link kind for a connector into it from a parent, or
    /// `3` (gap) across missed frames inside the track.
    pub kind: Option<u8>,
    /// `[t, z, y, x]`, level-0 voxels.
    pub points: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailsResponse {
    pub t: u32,
    /// Tracks in view before the `max` cap.
    pub total_tracks: usize,
    pub drift_applied: bool,
    pub segments: Vec<TrailSegment>,
    /// Divisions and merges inside the window.
    pub events: Vec<TrailEvent>,
}

/// A lineage event a trail passes through: a division (`kind` 1) at the dividing track's last
/// detection, or a merge (`kind` 2) at the merged track's first detection.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailEvent {
    /// The dividing track, or the track a merge produced.
    pub track: u64,
    pub kind: u8,
    /// `[t, z, y, x]`, level-0 voxels.
    pub at: [f64; 4],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesPoint {
    pub t: u32,
    pub elapsed: Option<f64>,
    pub value: Option<f64>,
    pub id: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackSeries {
    pub track_id: u64,
    pub points: Vec<SeriesPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BandBin {
    pub t: u32,
    pub count: usize,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BandResponse {
    pub tracks: usize,
    pub bins: Vec<BandBin>,
    pub lines: Vec<TrackSeries>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Track 1 (t 0–1) divides into 2 and 3 (t 2–3); 2 and 3 merge into 4 (t 4–5): a bubble.
    /// Track 5 (t 0–5) is alone.
    fn fixture() -> TrackingSet {
        let ids: Vec<u64> = vec![10, 11, 20, 21, 30, 31, 40, 41, 50, 51, 52, 53, 54, 55];
        let tracks: Vec<f64> = vec![1., 1., 2., 2., 3., 3., 4., 4., 5., 5., 5., 5., 5., 5.];
        let times: Vec<u32> = vec![0, 1, 2, 3, 2, 3, 4, 5, 0, 1, 2, 3, 4, 5];
        TrackingSet::build(TrackingInput {
            detections: "cells".into(),
            track_column: "track_id".into(),
            time_column: Some("t_index".into()),
            elapsed_column: None,
            label: Some("cells".into()),
            track_label: None,
            linker: Some("segment-lap".into()),
            drift_voxels: None,
            ids: &ids,
            track_ids: &tracks,
            times: &times,
            links: vec![
                (10, 11, KIND_CONTINUE),
                (11, 20, KIND_DIVIDE),
                (11, 30, KIND_DIVIDE),
                (21, 40, KIND_MERGE),
                (31, 40, KIND_MERGE),
                (50, 51, KIND_CONTINUE),
            ],
            reasons: HashMap::from([(1, (0, 3)), (4, (4, 0))]),
        })
        .unwrap()
    }

    #[test]
    fn the_index_holds_rows_in_time_order_and_track_level_edges() {
        let set = fixture();
        assert_eq!(set.tracks.len(), 5);
        assert_eq!(
            set.tracks[&1].children,
            vec![
                TrackEdge {
                    track: 2,
                    kind: KIND_DIVIDE
                },
                TrackEdge {
                    track: 3,
                    kind: KIND_DIVIDE
                }
            ]
        );
        assert_eq!(set.tracks[&4].parents.len(), 2);
        assert_eq!((set.tracks[&5].t_start, set.tracks[&5].t_end), (0, 5));
        assert_eq!(set.tracks[&1].end_reason, Some(3));
        assert_eq!(set.track_of(6), Some(4));
        assert_eq!(set.summary().branching_tracks, 2);
    }

    #[test]
    fn lineage_walks_up_down_or_the_whole_component() {
        let set = fixture();
        let whole = set.lineage(2, None, None, 100);
        assert_eq!(
            whole.tracks.iter().map(|t| t.track_id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        let down = set.lineage(1, Some(0), Some(1), 100);
        assert_eq!(
            down.tracks.iter().map(|t| t.track_id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(down.tracks.iter().all(|t| t.generation >= 0));
        let capped = set.lineage(1, None, None, 2);
        assert!(capped.truncated && capped.tracks.len() == 2);
        assert!(set.lineage(99, None, None, 10).tracks.is_empty());
    }

    #[test]
    fn the_overview_finds_branching_lineages_and_bubbles() {
        let set = fixture();
        let all = set.overview(1, false, 3, 10);
        assert_eq!(all.len(), 1, "track 5 never branches");
        assert_eq!(
            (
                all[0].root,
                all[0].tracks,
                all[0].branch_events,
                all[0].bubbles
            ),
            (1, 4, 2, 1)
        );
        assert_eq!(set.overview(1, true, 3, 10).len(), 1);
        // A tighter bubble window does not reach the merge two frames after the split.
        assert!(set.overview(1, true, 1, 10).is_empty());
    }

    #[test]
    fn track_statistics_spread_over_every_row_of_a_track() {
        let set = fixture();
        let values: Vec<f64> = (0..14).map(f64::from).collect();
        let delta = set.track_statistic(&values, TrackStat::Delta);
        assert_eq!(delta[8], 5.0, "track 5: rows 8..13");
        assert_eq!(delta[13], 5.0);
        let length = set.track_statistic(&values, TrackStat::Length);
        assert_eq!(length[0], 2.0);
        let mean = set.track_statistic(&values, TrackStat::Mean);
        assert_eq!(mean[0], 0.5);
    }
}
