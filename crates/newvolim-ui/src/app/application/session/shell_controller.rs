//! Sole reactive owner for browser-shell presentation state.

use leptos::prelude::{ReadSignal, RwSignal, Set, Update};
use wasm_bindgen::JsValue;

#[derive(Clone, Copy)]
pub(in crate::app) struct SessionShellController {
    layout_revision: RwSignal<u32>,
    status: RwSignal<String>,
    error: RwSignal<Option<String>>,
    notice: RwSignal<Option<String>>,
    busy: RwSignal<bool>,
}

impl SessionShellController {
    pub(in crate::app) fn new() -> Self {
        Self {
            layout_revision: RwSignal::new(0),
            status: RwSignal::new("Not connected".into()),
            error: RwSignal::new(None),
            notice: RwSignal::new(None),
            busy: RwSignal::new(false),
        }
    }

    pub(in crate::app) fn layout_revision(self) -> ReadSignal<u32> {
        self.layout_revision.read_only()
    }

    pub(in crate::app) fn status_projection(self) -> ReadSignal<String> {
        self.status.read_only()
    }

    pub(in crate::app) fn error_projection(self) -> ReadSignal<Option<String>> {
        self.error.read_only()
    }

    pub(in crate::app) fn notice_projection(self) -> ReadSignal<Option<String>> {
        self.notice.read_only()
    }

    pub(in crate::app) fn busy_projection(self) -> ReadSignal<bool> {
        self.busy.read_only()
    }

    pub(in crate::app) fn status(self, message: impl Into<String>) {
        self.status.set(message.into());
    }

    pub(in crate::app) fn update_status(self, update: impl FnOnce(&mut String)) {
        self.status.update(update);
    }

    pub(in crate::app) fn clear_error(self) {
        self.error.set(None);
    }

    pub(in crate::app) fn error(self, message: Option<String>) {
        self.error.set(message);
    }

    pub(in crate::app) fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&JsValue::from_str(&message));
        self.error.set(Some(message));
    }

    pub(in crate::app) fn notice(self, message: Option<String>) {
        self.notice.set(message);
    }

    pub(in crate::app) fn busy(self, busy: bool) {
        self.busy.set(busy);
    }

    pub(in crate::app) fn layout_changed(self) {
        self.layout_revision
            .update(|revision| *revision = revision.wrapping_add(1));
    }
}
