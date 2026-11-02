//! Measurement view state.
use newvolim_protocol::MeasurementSummary;

#[derive(Clone, Debug, PartialEq)]
pub struct MeasurementUiState {
    pub summary: MeasurementSummary,
    pub expanded: bool,
    pub color_by: Option<usize>,
    pub filter: Option<[f64; 2]>,
}
