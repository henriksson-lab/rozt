// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct ObjectUiState {
    pub summary: ObjectSummary,
    pub expanded: bool,
    pub visible: bool,
    pub color: [u8; 3],
    pub opacity: f64,
    pub size: f64,
    pub slab: f64,
    pub color_by: Option<usize>,
    /// Numeric column of voxel counts that sizes 3D markers as spheres (radius ∝ ∛count).
    pub size_by: Option<usize>,
    pub filters: Vec<Option<[f64; 2]>>,
    /// Colour `color_by` as categories (hashed like label ids) instead of on a ramp.
    pub categorical: bool,
    /// Independently queried points and density state for each orthogonal pane.
    pub plane_points: PerPlane<Vec<ObjectPoint>>,
    pub plane_totals: PerPlane<usize>,
    pub plane_too_dense: PerPlane<bool>,
    /// Each point set is a deterministic sample of its plane's total when true.
    pub plane_decimated: PerPlane<bool>,
    pub selected: Option<serde_json::Value>,
    /// Restrict all 3D object overlays to this layer's selected identity.
    pub isolate_selected_3d: bool,
    pub review: Option<ReviewSummary>,
    pub display_mode: ObjectDisplayMode,
}
