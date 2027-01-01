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
    /// Attached fittings (`rozt.fitting/1` documents held by the server) with their display settings. The view
    /// stores references, not copies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fittings: Vec<FittingViewState>,
}

/// A composed placement with rounding noise removed from its rotation: components below 1e-9 become zero, so
/// an axis-aligned pose stays exactly axis-aligned (renderers treat any tilt as an oblique layer).
fn without_rounding_noise(placement: RigidPlacement) -> RigidPlacement {
    let rotation = placement.rotation_xyzw.map(|v| if v.abs() < 1e-9 { 0.0 } else { v });
    RigidPlacement::new(rotation, placement.translation_xyz).unwrap_or(placement)
}

/// A fitting attached to a view, and how its link sets are shown.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingViewState {
    /// Fitting ID (`GET /v1/fittings/{id}`).
    pub id: String,
    /// Pin a revision; the newest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// The arrangement last applied (shown as current in the ribbon; placements come from the view itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_arrangement: Option<String>,
    /// Shown link sets. Empty: every set is shown; otherwise sets not listed are hidden.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_sets: Vec<LinkSetViewState>,
    #[serde(default)]
    pub style: LinkStyle,
    /// Draw this fitting's overlays at all (links, their end points and labels, in 2D and 3D). Off hides
    /// them without changing the per-set, per-category or style settings, which return as they were.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub show_overlays: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkSetViewState {
    pub id: String,
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Categories hidden in addition to those the document hides by default; `shownCategories` overrides
    /// a document default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_categories: Vec<String>,
}

/// What link colour or width encodes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkEncoding {
    /// Colour: per category; width: constant.
    #[default]
    Category,
    Score,
    /// Current length between the endpoints (the live residual of the arrangement).
    Length,
    /// One colour per link set.
    Set,
    /// Constant.
    None,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkStyle {
    #[serde(default)]
    pub color_by: LinkEncoding,
    #[serde(default = "default_width_by")]
    pub width_by: LinkEncoding,
    /// Base line width in CSS pixels.
    #[serde(default = "default_link_width")]
    pub width: f32,
    /// Hide links whose score is below this (links without a score stay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f64>,
    /// Draw links in the 3D view.
    #[serde(default = "default_true")]
    pub show_3d: bool,
}

fn default_width_by() -> LinkEncoding {
    LinkEncoding::None
}

fn default_link_width() -> f32 {
    2.0
}

impl Default for LinkStyle {
    fn default() -> Self {
        Self { color_by: LinkEncoding::Category, width_by: LinkEncoding::None, width: 2.0, min_score: None, show_3d: true }
    }
}

impl FittingViewState {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), revision: None, active_arrangement: None, link_sets: Vec::new(), style: LinkStyle::default(), show_overlays: true }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id_ok = |id: &str| {
            !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        };
        if !id_ok(&self.id) || self.link_sets.iter().any(|s| !id_ok(&s.id)) {
            return Err("viewer snapshot has an invalid fitting or link set id".into());
        }
        if !self.style.width.is_finite()
            || !(0.25..=32.0).contains(&self.style.width)
            || self.style.min_score.is_some_and(|v| !v.is_finite())
        {
            return Err("viewer snapshot has an invalid link style".into());
        }
        Ok(())
    }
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
    /// The same scene with an unrotated reference image. Every pane, camera and slice is expressed in the
    /// reference image's own frame, so a rotated reference (`primary` with a rotating placement) shows
    /// exactly what this snapshot shows: each placement composed with the inverse of the reference
    /// placement and then the reference's translation, which the reference keeps. Snapshots without a
    /// rotated reference, or with legacy translation-only instances, are returned unchanged.
    pub fn with_unrotated_reference(&self) -> Self {
        let Some(reference) = self
            .image_instances
            .iter()
            .find(|instance| instance.instance_id == "primary")
            .and_then(|instance| instance.placement)
        else {
            return self.clone();
        };
        if reference.rotation_xyzw == [0.0, 0.0, 0.0, 1.0]
            || self.image_instances.iter().any(|instance| instance.placement.is_none())
        {
            return self.clone();
        }
        // Keep the reference's translation, so world coordinates (position readouts) stay close.
        let (Ok(inverse), Ok(translation)) =
            (reference.inverse(), RigidPlacement::new([0.0, 0.0, 0.0, 1.0], reference.translation_xyz))
        else {
            return self.clone();
        };
        let mut out = self.clone();
        for instance in &mut out.image_instances {
            instance.placement = if instance.instance_id == "primary" {
                Some(translation)
            } else {
                instance
                    .placement
                    .and_then(|placement| placement.then(inverse).and_then(|p| p.then(translation)).ok())
                    .map(without_rounding_noise)
            };
        }
        for overlay in &mut out.instance_overlays {
            if let Some(owner) = out.image_instances.iter().find(|i| i.instance_id == overlay.instance_id) {
                if let Some(placement) = owner.placement {
                    overlay.placement = placement;
                }
            }
        }
        out
    }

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
        let mut fittings = std::collections::HashSet::new();
        for fitting in &self.fittings {
            fitting.validate()?;
            if !fittings.insert(fitting.id.as_str()) {
                return Err("viewer snapshot attaches a fitting twice".into());
            }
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
    /// Per-slot pane configuration of the grid layout, by slot index (0 top-left, 1 bottom-left,
    /// 2 top-right, 3 bottom-right). Missing slots keep the layout's default content.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_slots: Vec<PaneSlotConfig>,
    /// Named plane positions stored with a view. Choosing one sets the active pane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plane_bookmarks: Vec<PlaneBookmark>,
    /// Linked cursor: the 3D position under the pointer in one 2D pane is marked in every other
    /// pane (projected into its plane). Off by default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub linked_cursor: bool,
}

/// What one grid slot shows.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PaneSlotContent {
    Xy,
    Xz,
    Yz,
    Volume,
    Spectrum,
}

impl PaneSlotContent {
    pub fn plane(self) -> Option<OrthogonalPlane> {
        match self {
            Self::Xy => Some(OrthogonalPlane::Xy),
            Self::Xz => Some(OrthogonalPlane::Xz),
            Self::Yz => Some(OrthogonalPlane::Yz),
            Self::Volume | Self::Spectrum => None,
        }
    }

    pub fn from_plane(plane: OrthogonalPlane) -> Self {
        match plane {
            OrthogonalPlane::Xy => Self::Xy,
            OrthogonalPlane::Xz => Self::Xz,
            OrthogonalPlane::Yz => Self::Yz,
        }
    }
}

/// One grid slot: its content, how its plane follows the shared crosshair, and its slab.
///
/// A slot with `lockCenter` (the default) shows the crosshair's plane shifted by `cutOffset`
/// slices of the reference image along the slot's normal; e.g. two XY slots at offsets 0 and 5
/// show two linked planes that move together. An unlocked slot keeps its own `cut`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaneSlotConfig {
    pub slot: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<PaneSlotContent>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub lock_center: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cut_offset: i32,
    /// Reference-image slice an unlocked slot shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<u32>,
    #[serde(default, skip_serializing_if = "PlaneSlab::is_single")]
    pub slab: PlaneSlab,
}

impl PaneSlotConfig {
    pub fn new(slot: u8) -> Self {
        Self {
            slot,
            content: None,
            lock_center: true,
            cut_offset: 0,
            cut: None,
            slab: PlaneSlab::default(),
        }
    }
}

/// How a thick slab of slices is reduced to one 2D image.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SlabReduction {
    #[default]
    Max,
    Mean,
    Min,
}

impl SlabReduction {
    pub const fn token(self) -> &'static str {
        match self {
            Self::Max => "max",
            Self::Mean => "mean",
            Self::Min => "min",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        match token {
            "max" => Some(Self::Max),
            "mean" => Some(Self::Mean),
            "min" => Some(Self::Min),
            _ => None,
        }
    }
}

/// Where a slab lies relative to the plane's cut slice.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SlabAnchor {
    /// Centred on the cut.
    #[default]
    Centered,
    /// The cut and the slices before it (lower indices).
    Before,
    /// The cut and the slices after it (higher indices).
    After,
}

/// Thick-slab projection of one 2D plane, in slices of the reference image (the view's voxel
/// grid). `slices <= 1` is the ordinary single plane.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaneSlab {
    #[serde(default = "default_slab_slices")]
    pub slices: u32,
    #[serde(default)]
    pub reduction: SlabReduction,
    #[serde(default)]
    pub anchor: SlabAnchor,
}

/// Largest slab, in reference slices, a 2D plane may project.
pub const MAX_PLANE_SLAB_SLICES: u32 = 512;

impl Default for PlaneSlab {
    fn default() -> Self {
        Self {
            slices: 1,
            reduction: SlabReduction::Max,
            anchor: SlabAnchor::Centered,
        }
    }
}

impl PlaneSlab {
    pub fn is_single(&self) -> bool {
        self.slices <= 1
    }

    /// Slices before and after the cut, in reference slices.
    pub fn extent_before_after(&self) -> (u32, u32) {
        let n = self.slices.clamp(1, MAX_PLANE_SLAB_SLICES);
        match self.anchor {
            SlabAnchor::Centered => ((n - 1) / 2, n / 2),
            SlabAnchor::Before => (n - 1, 0),
            SlabAnchor::After => (0, n - 1),
        }
    }
}

/// A named plane position. Axes left `None` keep their current position, so a bookmark may
/// name just one cut (e.g. a Z level) or a full crosshair. When chosen for a pane, `plane` and
/// `slab` (if present) also set that pane's content and slab.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaneBookmark {
    pub name: String,
    /// Reference-image voxel indices (the crosshair) per axis.
    #[serde(default)]
    pub position_xyz: [Option<u32>; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane: Option<OrthogonalPlane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slab: Option<PlaneSlab>,
    /// Sets the pane's center lock offset (`cutOffset`) and locks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_offset: Option<i32>,
}

const fn default_slab_slices() -> u32 {
    1
}
fn is_zero(value: &i32) -> bool {
    *value == 0
}
fn is_true(value: &bool) -> bool {
    *value
}
fn is_false(value: &bool) -> bool {
    !*value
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
            pane_slots: Vec::new(),
            plane_bookmarks: Vec::new(),
            linked_cursor: false,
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
            fittings: Vec::new(),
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

    #[test]
    fn fitting_view_state_round_trips_and_defaults() {
        let mut view = snapshot(Vec::new());
        let json = serde_json::to_value(&view).unwrap();
        assert!(json.get("fittings").is_none(), "an empty list is not written");
        let state: FittingViewState = serde_json::from_value(serde_json::json!({
            "id": "demo-fit",
            "linkSets": [{"id": "evidence", "hiddenCategories": ["candidate"]}],
            "style": {"colorBy": "score", "widthBy": "length", "minScore": 0.5}
        }))
        .unwrap();
        assert!(state.link_sets[0].visible);
        assert_eq!(state.style.width, 2.0);
        assert!(state.style.show_3d);
        assert!(state.show_overlays, "overlays are shown by default");
        assert!(serde_json::to_value(&state).unwrap().get("showOverlays").is_none(), "the default is not written");
        let mut hidden = state.clone();
        hidden.show_overlays = false;
        let json = serde_json::to_value(&hidden).unwrap();
        assert_eq!(json["showOverlays"], false);
        let back: FittingViewState = serde_json::from_value(json).unwrap();
        assert_eq!(back, hidden, "hiding keeps the set, category and style settings");
        view.fittings.push(state);
        view.validate().unwrap();
        let back: ViewerSnapshot = serde_json::from_value(serde_json::to_value(&view).unwrap()).unwrap();
        assert_eq!(back, view);
        view.fittings.push(view.fittings[0].clone());
        assert!(view.validate().is_err(), "the same fitting twice");
        view.fittings.truncate(1);
        view.fittings[0].style.width = f32::NAN;
        assert!(view.validate().is_err());
    }

    #[test]
    fn a_rotated_reference_is_expressed_by_its_inverse() {
        let instance = |id: &str, placement: RigidPlacement| SavedImageInstance {
            instance_id: id.into(),
            dataset_id: id.into(),
            source_revision: "r".into(),
            visible: true,
            translation_xyz: [0.0; 3],
            placement: Some(placement),
            deformation: None,
            pick_excluded: false,
        };
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let reference = RigidPlacement::new([0.0, 0.0, h, h], [10.0, -4.0, 2.0]).unwrap();
        let peer = RigidPlacement::new([h, 0.0, 0.0, h], [3.0, 5.0, 7.0]).unwrap();
        let view = snapshot(vec![instance("primary", reference), instance("peer", peer)]);
        let unrotated = view.with_unrotated_reference();
        let new_reference = unrotated.image_instances[0].placement.unwrap();
        assert_eq!(new_reference.rotation_xyzw, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(new_reference.translation_xyz, reference.translation_xyz);
        // The peer relative to the reference is unchanged.
        let before = peer.then(reference.inverse().unwrap()).unwrap();
        let after = unrotated.image_instances[1].placement.unwrap().then(new_reference.inverse().unwrap()).unwrap();
        for p in [[1.0, 2.0, 3.0], [-5.0, 0.5, 9.0]] {
            let (a, b) = (before.transform_point(p), after.transform_point(p));
            assert!((0..3).all(|d| (a[d] - b[d]).abs() < 1e-9));
        }
        unrotated.validate().unwrap();
        // Rotations about z only stay exactly about z.
        let z_peer = RigidPlacement::new([0.0, 0.0, 0.3, 0.9539392014169457], [1.0, 2.0, 3.0]).unwrap();
        let z_ref = RigidPlacement::new([0.0, 0.0, -0.2, 0.9797958971132712], [4.0, 0.0, 0.0]).unwrap();
        let z_view = snapshot(vec![instance("primary", z_ref), instance("peer", z_peer)]).with_unrotated_reference();
        let q = z_view.image_instances[1].placement.unwrap().rotation_xyzw;
        assert_eq!((q[0], q[1]), (0.0, 0.0));
        // An unrotated reference keeps the snapshot as it is.
        let plain = snapshot(vec![instance("primary", RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [1.0, 2.0, 3.0]).unwrap()), instance("peer", peer)]);
        assert_eq!(plain.with_unrotated_reference(), plain);
    }
}
