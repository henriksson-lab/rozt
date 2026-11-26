//! Durable viewer snapshots, personal bookmarks and immutable shared views.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::coordinates::placement::{ImageInstanceOverlays, RigidPlacement};
use crate::coordinates::plane::OrthogonalPlane;
use crate::render::features::TimeSelectionPolicy;
use crate::render::movie::SceneSnapshot;

pub const VIEWER_SNAPSHOT_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewerSnapshot {
    pub schema_version: u32,
    pub scene: SceneSnapshot,
    #[serde(default)]
    pub workspace: WorkspaceView,
    #[serde(default)]
    pub slice_channel_windows: Vec<SavedChannelWindow>,
    /// Peer image instances in compositing order. Dataset identity and occurrence identity are
    /// separate so the same source may be loaded more than once with different placement.
    #[serde(default)]
    pub image_instances: Vec<SavedImageInstance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance_overlays: Vec<ImageInstanceOverlays>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<AnalysisView>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedImageInstance {
    pub instance_id: String,
    pub dataset_id: String,
    pub source_revision: String,
    pub visible: bool,
    pub translation_xyz: [f64; 3],
    /// Version 2 proper placement after source calibration. Missing in legacy views;
    /// translation_xyz then denotes the old effective source-origin translation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<RigidPlacement>,
    /// Optional `bspline_displacement_v1` control grid in this instance's own physical frame.
    /// Absent: the dataset's sidecar (if any) applies when the view is restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deformation: Option<crate::coordinates::bspline::BSplineDisplacementV1>,
    /// Viewer option: context picking (2D and 3D) ignores this instance.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pick_excluded: bool,
}

impl SavedImageInstance {
    /// Upgrade the legacy absolute effective origin using the matching source
    /// calibration. Call only after verifying source_revision against that source.
    pub fn placement_for_source_origin(
        &self,
        authored_origin: [f64; 3],
    ) -> Result<RigidPlacement, String> {
        if authored_origin.iter().any(|v| !v.is_finite()) {
            return Err("source calibration origin must be finite".into());
        }
        match self.placement {
            Some(placement) => placement.validated(),
            None => RigidPlacement::new(
                [0., 0., 0., 1.],
                std::array::from_fn(|d| self.translation_xyz[d] - authored_origin[d]),
            ),
        }
    }
}

/// Explicit proper physical placement. This does not overload the legacy
/// absolute-origin translation endpoint or accept a camera quaternion.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstancePlacementEdit {
    pub placement: RigidPlacement,
    pub source_revision: String,
    pub physical_unit: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceAddRequest {
    pub dataset_id: String,
    pub instance_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceOrderEdit {
    pub direction: i8,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceTransformEdit {
    pub translation_xyz: [f64; 3],
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceDisplayStateRequest {
    pub instances: Vec<ImageInstanceDisplayState>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceDisplayState {
    pub instance_id: String,
    pub visible: bool,
    pub translation_xyz: [f64; 3],
    pub channels: Vec<ImageChannelDisplayState>,
    /// New clients send canonical placement; legacy clients retain absolute-origin translation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<RigidPlacement>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageChannelDisplayState {
    pub source_index: u32,
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window: [f64; 2],
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedChannelWindow {
    pub dataset_id: String,
    pub layer_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    pub source_index_fallback: u32,
    pub window: [f64; 2],
}

impl ViewerSnapshot {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 && self.schema_version != VIEWER_SNAPSHOT_VERSION {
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
        for instance in &self.image_instances {
            if let Some(placement) = instance.placement {
                if self.schema_version == 1 {
                    return Err("schema-1 viewer snapshots cannot carry rigid placements".into());
                }
                placement.validated()?;
            }
            if let Some(field) = instance.deformation.as_ref() {
                field.validate()?;
            }
        }
        for overlay in &self.instance_overlays {
            let owner = self
                .image_instances
                .iter()
                .find(|i| i.instance_id == overlay.instance_id)
                .ok_or("saved overlay owner is absent")?;
            if owner.source_revision != overlay.source_revision
                || owner.placement != Some(overlay.placement)
            {
                return Err("saved overlay source/placement does not match its image".into());
            }
        }
        let mut instances = std::collections::HashSet::new();
        if self.image_instances.iter().any(|instance| {
            instance.instance_id.trim().is_empty()
                || instance.dataset_id.trim().is_empty()
                || instance.source_revision.trim().is_empty()
                || !instances.insert(instance.instance_id.as_str())
                || instance
                    .translation_xyz
                    .iter()
                    .any(|value| !value.is_finite())
        }) {
            return Err("viewer snapshot has an invalid or duplicate image instance".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceView {
    #[serde(default)]
    pub pane_preset: PersistedUiCapability,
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
    /// How sparse time series choose data for this dataset tab.
    #[serde(default)]
    pub time_selection_policy: TimeSelectionPolicy,
}

impl Default for WorkspaceView {
    fn default() -> Self {
        Self {
            pane_preset: PersistedUiCapability::pane_default(),
            zoom_2d: default_zoom_2d(),
            analysis_split_ratio: default_split(),
            grid_split_ratio: default_grid_split(),
            centered_2d_zoom: true,
            image_volume_visible: true,
            time_selection_policy: TimeSelectionPolicy::default(),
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

/// Stable persistence envelope for a UI capability.
///
/// `settings` deliberately remains opaque to the protocol crate. A browser build which does not
/// know, or did not compile, the capability can therefore load and save a snapshot without
/// discarding settings owned by a newer or optional adapter.
#[derive(Clone, Debug, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersistedUiCapability {
    pub id: String,
    pub version: u16,
    #[serde(default)]
    pub settings: serde_json::Value,
}

impl<'de> Deserialize<'de> for PersistedUiCapability {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Envelope {
            id: String,
            version: u16,
            #[serde(default)]
            settings: serde_json::Value,
        }

        let value = serde_json::Value::deserialize(deserializer)?;
        if let Some(legacy) = value.as_str() {
            let (id, view_mode) = match legacy {
                "volumeReview" => ("pane.volume-review", "grid"),
                "volumeGate" => ("pane.volume-gate", "grid"),
                "volumeMovie" => ("pane.volume-movie", "grid"),
                "twoDReview" => ("pane.2d-review", "xy"),
                "twoDGate" => ("pane.2d-gate", "xy"),
                "twoDProfile" => ("pane.2d-profile", "xy"),
                "twoDLineage" => ("pane.2d-lineage", "xy"),
                "twoDSeries" => ("pane.2d-series", "xy"),
                "twoDMovie" => ("pane.2d-movie", "xy"),
                "xz" => ("pane.2d-review", "xz"),
                "yz" => ("pane.2d-review", "yz"),
                "volume" => ("pane.volume-review", "volume"),
                _ => return Err(serde::de::Error::custom("unknown legacy pane preset")),
            };
            return Ok(Self {
                id: id.into(),
                version: 1,
                settings: serde_json::json!({ "viewMode": view_mode }),
            });
        }
        let envelope: Envelope = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: envelope.id,
            version: envelope.version,
            settings: envelope.settings,
        })
    }
}

impl PersistedUiCapability {
    pub fn pane_default() -> Self {
        Self {
            id: "pane.volume-review".into(),
            version: 1,
            settings: serde_json::json!({ "viewMode": "grid" }),
        }
    }
}

impl Default for PersistedUiCapability {
    fn default() -> Self {
        Self::pane_default()
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum AnalysisView {
    LineProfile {
        plane: OrthogonalPlane,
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
    pub applied_channels: u64,
    #[serde(default)]
    pub applied_layers: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MovieCamera, MovieOverlayState, MovieProjection, SceneSnapshot};

    fn snapshot(instances: Vec<SavedImageInstance>) -> ViewerSnapshot {
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            instance_overlays: Vec::new(),
            scene: SceneSnapshot {
                camera: MovieCamera {
                    orientation: [0.0, 0.0, 0.0, 1.0],
                    focus_xyz: [0.0; 3],
                    zoom: 1.0,
                    projection: MovieProjection::Orthographic,
                },
                timepoint: 0,
                channels: Vec::new(),
                layers: Vec::new(),
                label_styles: Vec::new(),
                object_overlays: Vec::new(),
                slices_xyz: [0.0; 3],
                depth_scale: 1.0,
                overlays: MovieOverlayState::default(),
            },
            workspace: WorkspaceView::default(),
            slice_channel_windows: Vec::new(),
            image_instances: instances,
            analysis: None,
        }
    }

    #[test]
    fn legacy_origin_migration_and_new_pose_round_trip_are_distinct() {
        let instance = SavedImageInstance {
            instance_id: "peer".into(),
            dataset_id: "moving".into(),
            source_revision: "rev".into(),
            visible: true,
            translation_xyz: [15., 18., 40.],
            placement: None,
            deformation: None,
            pick_excluded: false,
        };
        let old = instance
            .placement_for_source_origin([10., 20., 30.])
            .unwrap();
        assert_eq!(old.translation_xyz, [5., -2., 10.]);
        assert_eq!(
            old.transform_point([10., 20., 30.]),
            instance.translation_xyz
        );
        let mut legacy = snapshot(vec![instance.clone()]);
        legacy.schema_version = 1;
        legacy.validate().unwrap();
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let pose = RigidPlacement::new([q, 0., 0., q], [12., 13., 14.]).unwrap();
        let mut modern = instance;
        modern.placement = Some(pose);
        assert_eq!(
            modern.placement_for_source_origin([10., 20., 30.]).unwrap(),
            pose
        );
        let value = snapshot(vec![modern]);
        value.validate().unwrap();
        let wire = serde_json::to_string(&value).unwrap();
        assert_eq!(
            serde_json::from_str::<ViewerSnapshot>(&wire).unwrap(),
            value
        );
        let mut invalid = value;
        invalid.schema_version = 1;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn image_instances_are_strict_ordered_and_uniquely_identified() {
        let primary = SavedImageInstance {
            instance_id: "primary".into(),
            dataset_id: "round-a".into(),
            source_revision: "revision-a".into(),
            visible: true,
            translation_xyz: [0.0; 3],
            placement: None,
            deformation: None,
            pick_excluded: false,
        };
        let peer = SavedImageInstance {
            instance_id: "aligned-copy".into(),
            dataset_id: "round-b".into(),
            source_revision: "revision-b".into(),
            visible: false,
            translation_xyz: [1.25, -2.5, 3.75],
            placement: None,
            deformation: None,
            pick_excluded: true,
        };
        let value = snapshot(vec![primary.clone(), peer.clone()]);
        value.validate().unwrap();
        let wire = serde_json::to_value(&value).unwrap();
        assert_eq!(wire["imageInstances"][1]["instanceId"], "aligned-copy");
        assert_eq!(wire["imageInstances"][1]["translationXyz"][2], 3.75);
        assert_eq!(wire["imageInstances"][1]["pickExcluded"], true);
        assert!(wire["imageInstances"][0].get("pickExcluded").is_none());
        assert_eq!(
            serde_json::from_value::<ViewerSnapshot>(wire).unwrap(),
            value
        );

        assert!(snapshot(vec![primary.clone(), primary]).validate().is_err());
        let mut invalid = peer;
        invalid.translation_xyz[0] = f64::NAN;
        assert!(snapshot(vec![invalid]).validate().is_err());
    }

    #[test]
    fn pane_capability_envelope_preserves_unknown_settings_and_migrates_legacy_values() {
        let value = serde_json::json!({
            "id": "pane.future-comparison",
            "version": 7,
            "settings": { "future": [1, 2, 3], "nested": { "kept": true } }
        });
        let envelope: PersistedUiCapability = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(envelope).unwrap(), value);

        let migrated: PersistedUiCapability =
            serde_json::from_value(serde_json::json!("xz")).unwrap();
        assert_eq!(migrated.id, "pane.2d-review");
        assert_eq!(migrated.version, 1);
        assert_eq!(migrated.settings["viewMode"], "xz");
    }
}
