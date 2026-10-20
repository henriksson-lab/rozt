//! Durable viewer snapshots, personal bookmarks and immutable shared views.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::SceneSnapshot;

pub const VIEWER_SNAPSHOT_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewerSnapshot {
    pub schema_version: u32,
    pub scene: SceneSnapshot,
    #[serde(default)]
    pub workspace: WorkspaceView,
    #[serde(default)]
    pub slice_channel_windows: Vec<SavedChannelWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<AnalysisView>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedChannelWindow {
    pub dataset_id: String,
    pub layer_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    pub source_index_fallback: usize,
    pub window: [f64; 2],
}

impl ViewerSnapshot {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != VIEWER_SNAPSHOT_VERSION {
            return Err(format!(
                "unsupported viewer snapshot schema {}",
                self.schema_version
            ));
        }
        if self
            .workspace
            .zoom_2d
            .iter()
            .any(|v| !v.is_finite() || *v <= 0.0)
            || !self.workspace.analysis_split_ratio.is_finite()
            || !(0.05..=0.95).contains(&self.workspace.analysis_split_ratio)
            || self
                .workspace
                .grid_split_ratio
                .iter()
                .any(|v| !v.is_finite() || !(0.05..=0.95).contains(v))
        {
            return Err("viewer snapshot has invalid layout geometry".into());
        }
        let camera = &self.scene.camera;
        let quaternion_norm = camera
            .orientation
            .iter()
            .map(|value| value * value)
            .sum::<f32>();
        if !camera.zoom.is_finite()
            || camera.zoom <= 0.0
            || !quaternion_norm.is_finite()
            || quaternion_norm < 1e-12
            || camera.focus_xyz.iter().any(|value| !value.is_finite())
            || !self.scene.depth_scale.is_finite()
            || self.scene.depth_scale <= 0.0
        {
            return Err("viewer snapshot has invalid camera or depth state".into());
        }
        let mut channels = std::collections::HashSet::new();
        for channel in &self.scene.channels {
            if channel.dataset_id.trim().is_empty()
                || channel.layer_key.trim().is_empty()
                || !channels.insert(channel.stable_key())
                || channel.window.iter().any(|value| !value.is_finite())
                || channel.window[0] > channel.window[1]
                || !channel.opacity.is_finite()
                || !(0.0..=1.0).contains(&channel.opacity)
            {
                return Err("viewer snapshot has invalid or duplicate channel state".into());
            }
        }
        if self.slice_channel_windows.iter().any(|channel| {
            channel.dataset_id.trim().is_empty()
                || channel.layer_key.trim().is_empty()
                || channel.window.iter().any(|value| !value.is_finite())
                || channel.window[0] > channel.window[1]
        }) {
            return Err("viewer snapshot has an invalid 2D channel window".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceView {
    #[serde(default)]
    pub pane_preset: SavedPanePreset,
    #[serde(default = "default_zoom_2d")]
    pub zoom_2d: [f64; 3],
    #[serde(default = "default_split")]
    pub analysis_split_ratio: f64,
    #[serde(default = "default_grid_split")]
    pub grid_split_ratio: [f64; 2],
    /// Wheel zoom keeps the crosshair at the centre of a 2D pane. This is the predictable
    /// default for linked orthogonal panes; users can opt back into pointer-anchored zoom.
    #[serde(default = "default_true")]
    pub centered_2d_zoom: bool,
    /// Draw intensity image volumes in the 3D pane. Label and object overlays remain available
    /// when this is false.
    #[serde(default = "default_true")]
    pub image_volume_visible: bool,
}

impl Default for WorkspaceView {
    fn default() -> Self {
        Self {
            pane_preset: SavedPanePreset::default(),
            zoom_2d: default_zoom_2d(),
            analysis_split_ratio: default_split(),
            grid_split_ratio: default_grid_split(),
            centered_2d_zoom: true,
            image_volume_visible: true,
        }
    }
}

const fn default_zoom_2d() -> [f64; 3] {
    [1.0; 3]
}
const fn default_split() -> f64 {
    0.5
}
const fn default_grid_split() -> [f64; 2] {
    [0.5; 2]
}
const fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedPanePreset {
    #[default]
    VolumeReview,
    VolumeGate,
    VolumeMovie,
    TwoDReview,
    TwoDGate,
    TwoDProfile,
    TwoDLineage,
    TwoDSeries,
    TwoDMovie,
    Xz,
    Yz,
    Volume,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum AnalysisView {
    LineProfile {
        plane: crate::OrthogonalPlane,
        line: [[f64; 2]; 2],
        level: u32,
        #[serde(default)]
        normalize: bool,
    },
    Gate {
        object_table: String,
        plot: SavedGatePlot,
        x: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default)]
        gate: SavedGateDefinition,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedGatePlot {
    Histogram,
    Scatter,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedGateDefinition {
    #[serde(default)]
    pub all: Vec<SavedGateClause>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum SavedGateClause {
    Range {
        column: String,
        min: f64,
        max: f64,
    },
    Polygon {
        x: String,
        y: String,
        vertices: Vec<[f64; 2]>,
    },
    Frame {
        timepoint: u32,
    },
    Track {
        column: String,
        statistic: String,
        min: f64,
        max: f64,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookmarkCreate {
    pub name: String,
    pub snapshot: ViewerSnapshot,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookmarkUpdate {
    pub expected_revision: u64,
    pub name: String,
    pub snapshot: ViewerSnapshot,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bookmark {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub revision: u64,
    pub dataset_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_revision: Option<String>,
    pub snapshot: ViewerSnapshot,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BookmarkSummary {
    pub id: String,
    pub name: String,
    pub revision: u64,
    pub updated_at_ms: u64,
}

impl From<&Bookmark> for BookmarkSummary {
    fn from(value: &Bookmark) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            revision: value.revision,
            updated_at_ms: value.updated_at_ms,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareCurrentView {
    pub snapshot: ViewerSnapshot,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedView {
    pub token: String,
    pub dataset_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_revision: Option<String>,
    pub snapshot: ViewerSnapshot,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareLink {
    pub token: String,
    pub relative_url: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharedViewSummary {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_bookmark_id: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewApplyReport {
    #[serde(default)]
    pub applied_channels: usize,
    #[serde(default)]
    pub applied_layers: usize,
    #[serde(default)]
    pub warnings: Vec<String>,
}
