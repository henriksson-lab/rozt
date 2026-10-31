use crate::api::MeasurementSummary;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub struct MeasurementUiState {
    pub summary: MeasurementSummary,
    pub expanded: bool,
    pub color_by: Option<usize>,
    pub filter: Option<[f64; 2]>,
}
