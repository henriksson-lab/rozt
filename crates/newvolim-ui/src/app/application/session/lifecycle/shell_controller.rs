//! Sole reactive owner for browser-shell presentation state.
//! Part of the session lifecycle boundary.

use crate::session_shell::{SessionShellCommand, SessionShellState};
use leptos::prelude::{GetUntracked, ReadSignal, RwSignal, Set, Update};
use wasm_bindgen::JsValue;

#[derive(Clone, Copy)]
pub(in crate::app) struct SessionShellController {
    panel_open: RwSignal<bool>,
    origin_entry: RwSignal<String>,
    layout_revision: RwSignal<u32>,
    status: RwSignal<String>,
    error: RwSignal<Option<String>>,
    notice: RwSignal<Option<String>>,
    busy: RwSignal<bool>,
}

impl SessionShellController {
    pub(in crate::app) fn new() -> Self {
        Self {
            panel_open: RwSignal::new(true),
            origin_entry: RwSignal::new(String::new()),
            layout_revision: RwSignal::new(0),
            status: RwSignal::new("Not connected".into()),
            error: RwSignal::new(None),
            notice: RwSignal::new(None),
            busy: RwSignal::new(false),
        }
    }

    pub(in crate::app) fn panel_open_projection(self) -> ReadSignal<bool> {
        self.panel_open.read_only()
    }

    pub(in crate::app) fn origin_entry_projection(self) -> ReadSignal<String> {
        self.origin_entry.read_only()
    }

    pub(in crate::app) fn dispatch(self, command: SessionShellCommand) {
        let before = SessionShellState {
            panel_open: self.panel_open.get_untracked(),
            layout_revision: self.layout_revision.get_untracked(),
            origin_entry: self.origin_entry.get_untracked(),
            status: self.status.get_untracked(),
            error: self.error.get_untracked(),
            notice: self.notice.get_untracked(),
            busy: self.busy.get_untracked(),
        };
        let mut state = before.clone();
        state.apply(command);
        if state.panel_open != before.panel_open {
            self.panel_open.set(state.panel_open);
        }
        if state.layout_revision != before.layout_revision {
            self.layout_revision.set(state.layout_revision);
        }
        if state.origin_entry != before.origin_entry {
            self.origin_entry.set(state.origin_entry);
        }
        if state.status != before.status {
            self.status.set(state.status);
        }
        if state.error != before.error {
            self.error.set(state.error);
        }
        if state.notice != before.notice {
            self.notice.set(state.notice);
        }
        if state.busy != before.busy {
            self.busy.set(state.busy);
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
