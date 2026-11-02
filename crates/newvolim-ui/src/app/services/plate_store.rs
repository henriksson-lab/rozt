//! Plate workspace state and request identity service.

use crate::api::PlateDetail;
use crate::request_store::{PlateDisplayKey, PlateStore as PlateRequestStore};
use leptos::prelude::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum PlateDisplayMode {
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
pub(in crate::app) struct PlateDomainStore {
    pub(in crate::app) selected: ReadSignal<Option<PlateDetail>>,
    write_selected: WriteSignal<Option<PlateDetail>>,
    pub(in crate::app) selected_well: ReadSignal<Option<(String, String)>>,
    write_selected_well: WriteSignal<Option<(String, String)>>,
    pub(in crate::app) loading: ReadSignal<bool>,
    write_loading: WriteSignal<bool>,
    pub(in crate::app) error: ReadSignal<Option<String>>,
    write_error: WriteSignal<Option<String>>,
    pub(in crate::app) display: ReadSignal<PlateDisplayMode>,
    write_display: WriteSignal<PlateDisplayMode>,
    requests: StoredValue<PlateRequestStore>,
}

pub(in crate::app) enum PlateCommand {
    Closed,
    OpenStarted,
    PlateLoaded(PlateDetail),
    OpenFailed(String),
    WellSelected(Option<(String, String)>),
    DisplayChosen(PlateDisplayMode),
    ErrorCleared,
    LoadingFinished,
}

impl PlateDomainStore {
    pub fn new() -> Self {
        let (selected, write_selected) = signal(None);
        let (selected_well, write_selected_well) = signal(None);
        let (loading, write_loading) = signal(false);
        let (error, write_error) = signal(None);
        let (display, write_display) = signal(PlateDisplayMode::None);
        Self {
            selected,
            write_selected,
            selected_well,
            write_selected_well,
            loading,
            write_loading,
            error,
            write_error,
            display,
            write_display,
            requests: StoredValue::new(PlateRequestStore::default()),
        }
    }
    pub(in crate::app) fn apply(self, c: PlateCommand) {
        match c {
            PlateCommand::Closed => {
                self.write_selected.set(None);
                self.write_selected_well.set(None);
                self.write_loading.set(false);
                self.write_error.set(None);
            }
            PlateCommand::OpenStarted => {
                self.write_loading.set(true);
                self.write_error.set(None);
                self.write_selected_well.set(None);
            }
            PlateCommand::PlateLoaded(v) => {
                self.write_selected_well
                    .set(v.wells.first().map(|w| (w.row.clone(), w.column.clone())));
                self.write_selected.set(Some(v));
            }
            PlateCommand::OpenFailed(v) => self.write_error.set(Some(v)),
            PlateCommand::WellSelected(v) => self.write_selected_well.set(v),
            PlateCommand::DisplayChosen(v) => self.write_display.set(v),
            PlateCommand::ErrorCleared => self.write_error.set(None),
            PlateCommand::LoadingFinished => self.write_loading.set(false),
        }
    }
    pub(in crate::app) fn request_list(
        self,
        origin: String,
    ) -> (
        crate::lifecycle::RequestToken,
        crate::request_store::PlateQueryKey,
    ) {
        let mut request = None;
        self.requests
            .update_value(|store| request = Some(store.request_list(origin)));
        request.expect("plate request store is mounted")
    }
    pub(in crate::app) fn finish_list(
        self,
        t: crate::lifecycle::RequestToken,
        k: &crate::request_store::PlateQueryKey,
    ) -> bool {
        let mut accepted = false;
        self.requests
            .update_value(|store| accepted = store.finish_list(t, k));
        accepted
    }
    pub(in crate::app) fn fail_list(
        self,
        t: crate::lifecycle::RequestToken,
        k: &crate::request_store::PlateQueryKey,
        e: String,
    ) -> bool {
        let mut accepted = false;
        self.requests
            .update_value(|store| accepted = store.fail_list(t, k, e));
        accepted
    }
    pub(in crate::app) fn request_detail(
        self,
        origin: String,
        id: String,
        field: Option<u32>,
        display: PlateDisplayKey,
    ) -> (
        crate::lifecycle::RequestToken,
        crate::request_store::PlateQueryKey,
    ) {
        let mut request = None;
        self.requests
            .update_value(|store| request = Some(store.request_detail(origin, id, field, display)));
        request.expect("plate request store is mounted")
    }
    pub(in crate::app) fn finish_detail(
        self,
        t: crate::lifecycle::RequestToken,
        k: &crate::request_store::PlateQueryKey,
    ) -> bool {
        let mut accepted = false;
        self.requests
            .update_value(|store| accepted = store.finish_detail(t, k));
        accepted
    }
    pub(in crate::app) fn fail_detail(
        self,
        t: crate::lifecycle::RequestToken,
        k: &crate::request_store::PlateQueryKey,
        e: String,
    ) -> bool {
        let mut accepted = false;
        self.requests
            .update_value(|store| accepted = store.fail_detail(t, k, e));
        accepted
    }
}
