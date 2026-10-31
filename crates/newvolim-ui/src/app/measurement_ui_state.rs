// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct MeasurementUiState {
    pub summary: MeasurementSummary,
    pub expanded: bool,
    pub color_by: Option<usize>,
    pub filter: Option<[f64; 2]>,
}
