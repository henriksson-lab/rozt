//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::common::problem::QueryValueV1;
use crate::objects::gating::GateDefinition;
use crate::tracking::lineage::LineagePropertyValue;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackEdge {
    pub track: u64,
    pub kind: u8,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetectionPoint {
    pub row: usize,
    pub id: Option<u64>,
    pub t: u32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackDetail {
    pub track_id: u64,
    pub t_start: u32,
    pub t_end: u32,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub detections: Vec<DetectionPoint>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageTrack {
    pub track_id: u64,
    pub generation: i32,
    pub t_start: u32,
    pub t_end: u32,
    pub detections: usize,
    pub parents: Vec<TrackEdge>,
    pub children: Vec<TrackEdge>,
    pub start_reason: Option<u8>,
    pub end_reason: Option<u8>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageResponse {
    pub lineage_id: u64,
    pub root: u64,
    pub tracks: Vec<LineageTrack>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineageComponent {
    pub root: u64,
    #[serde(default)]
    pub root_name: Option<String>,
    pub tracks: usize,
    pub branch_events: usize,
    pub division_events: usize,
    pub bubbles: usize,
    pub t_start: u32,
    pub t_end: u32,
    pub annotated_divisions: usize,
    pub both: usize,
    pub one: usize,
    pub neither: usize,
    pub uncertain: usize,
    #[serde(default)]
    pub properties: BTreeMap<String, LineagePropertyValue>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedTrackingObject {
    pub id: u64,
    pub row: usize,
    pub track_id: u64,
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailSegment {
    pub track: u64,
    pub kind: Option<u8>,
    pub points: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailEvent {
    pub track: u64,
    pub kind: u8,
    pub at: [f64; 4],
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrailsResponse {
    pub t: u32,
    pub total_tracks: usize,
    pub drift_applied: bool,
    pub segments: Vec<TrailSegment>,
    #[serde(default)]
    pub events: Vec<TrailEvent>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeriesPoint {
    pub t: u32,
    pub elapsed: Option<f64>,
    pub value: Option<f64>,
    pub id: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackSeries {
    pub track_id: u64,
    pub points: Vec<SeriesPoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandBin {
    pub t: u32,
    pub count: usize,
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BandResponse {
    pub tracks: usize,
    pub bins: Vec<BandBin>,
    pub lines: Vec<TrackSeries>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingLineageQuery {
    pub up: Option<u32>,
    pub down: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingOverviewQuery {
    #[serde(default = "default_one_usize")]
    pub min_branches: usize,
    #[serde(default)]
    pub bubbles: bool,
    #[serde(default = "default_three_u32")]
    pub bubble_frames: u32,
    #[serde(default = "default_overview_limit")]
    pub limit: usize,
}

impl Default for TrackingOverviewQuery {
    fn default() -> Self {
        Self {
            min_branches: default_one_usize(),
            bubbles: false,
            bubble_frames: default_three_u32(),
            limit: default_overview_limit(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingTrailsQuery {
    pub t: u32,
    #[serde(default = "default_five_u32")]
    pub back: u32,
    #[serde(default)]
    pub forward: u32,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub z0: Option<f64>,
    pub z1: Option<f64>,
    #[serde(default)]
    pub drift: bool,
    #[serde(default = "default_trail_tracks")]
    pub max: usize,
    #[serde(default)]
    pub any_time: bool,
    pub tracks: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingSeriesQuery {
    pub tracks: String,
    pub column: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingSeriesBatchRequest {
    pub tracks: Vec<u64>,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrackingBandQuery {
    pub column: String,
    pub t: u32,
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub z0: Option<f64>,
    pub z1: Option<f64>,
    pub gate: Option<QueryValueV1<GateDefinition>>,
    #[serde(default = "default_band_lines")]
    pub lines: usize,
}

const fn default_one_usize() -> usize {
    1
}
const fn default_three_u32() -> u32 {
    3
}
const fn default_overview_limit() -> usize {
    200
}
const fn default_five_u32() -> u32 {
    5
}
const fn default_trail_tracks() -> usize {
    2_000
}
const fn default_band_lines() -> usize {
    50
}
