use super::{landmarks::LandmarkData, trace_graph::TraceGraphData};
use serde::{Deserialize, Serialize};

/// Typed semantic extension on a compatibility annotation geometry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum AnnotationSemantic {
    Landmark(LandmarkData),
    /// Axis-aligned bounds in the owning dataset's level-zero voxel-centre XYZ frame.
    Box3d(Box3dData),
    /// A connected or disconnected spatial graph, with explicit topology.
    Graph(TraceGraphData),
}

/// A dataset-bound spatial region. Instance placement never changes these source coordinates.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Box3dData {
    pub dataset_id: String,
    pub source_revision: String,
    pub min: [f64; 3],
    pub max: [f64; 3],
}
impl Box3dData {
    pub fn validate(&self) -> Result<(), String> {
        if self.dataset_id.trim().is_empty() || self.source_revision.trim().is_empty() {
            return Err("box source dataset and revision are required".into());
        }
        if (0..3).any(|a| !self.min[a].is_finite() || !self.max[a].is_finite() || self.min[a] >= self.max[a]) {
            return Err("box bounds must be finite and strictly ordered on XYZ".into());
        }
        Ok(())
    }
    pub fn corners(&self) -> [[f64; 3]; 8] {
        std::array::from_fn(|c| std::array::from_fn(|a| if c & (1 << a) == 0 {self.min[a]} else {self.max[a]}))
    }
    /// Keep the selected corner's identity when crossing an opposite face: clamp at a small
    /// source-space separation rather than swapping handles midway through a gesture.
    pub fn move_corner(&self, corner: usize, point: [f64; 3]) -> Option<Self> {
        if corner >= 8 || point.iter().any(|v| !v.is_finite()) { return None; }
        let mut next = self.clone();
        for a in 0..3 {
            let width=self.max[a]-self.min[a];
            let gap=(width*1e-6).max(1e-6).min(width);
            let original=if corner & (1 << a)==0 {self.min[a]}else{self.max[a]};
            if point[a]==original {continue;}
            if corner & (1 << a) == 0 { next.min[a] = point[a].min(self.max[a] - gap); }
            else { next.max[a] = point[a].max(self.min[a] + gap); }
        }
        Some(next)
    }
}
