//! Plate workspace state and request identity as one domain owner.

use crate::api::PlateDetail;
use crate::request_store::{PlateDisplayKey, PlateStore as PlateRequestStore};
use leptos::prelude::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PlateDisplayMode {
    None,
    Layout,
    Miniatures,
    Detections,
    Tracks,
    Statistics,
    Qc,
}

impl From<PlateDisplayMode> for PlateDisplayKey {
    fn from(value: PlateDisplayMode) -> Self {
        match value {
            PlateDisplayMode::None => Self::None,
            PlateDisplayMode::Layout => Self::Layout,
            PlateDisplayMode::Miniatures => Self::Miniatures,
            PlateDisplayMode::Detections => Self::Detections,
            PlateDisplayMode::Tracks => Self::Tracks,
            PlateDisplayMode::Statistics => Self::Statistics,
            PlateDisplayMode::Qc => Self::Qc,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PlateDomainStore {
    pub selected: RwSignal<Option<PlateDetail>>,
    pub selected_well: RwSignal<Option<(String, String)>>,
    pub loading: RwSignal<bool>,
    pub error: RwSignal<Option<String>>,
    pub display: RwSignal<PlateDisplayMode>,
    pub requests: StoredValue<PlateRequestStore>,
}

impl PlateDomainStore {
    pub fn new() -> Self {
        Self {
            selected: RwSignal::new(None),
            selected_well: RwSignal::new(None),
            loading: RwSignal::new(false),
            error: RwSignal::new(None),
            display: RwSignal::new(PlateDisplayMode::None),
            requests: StoredValue::new(PlateRequestStore::default()),
        }
    }
}
