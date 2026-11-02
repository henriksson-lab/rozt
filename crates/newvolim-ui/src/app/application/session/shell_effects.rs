//! Narrow browser-shell effect sink for independent service controllers.

use leptos::prelude::{RwSignal, Set};
use wasm_bindgen::JsValue;

#[derive(Clone, Copy)]
pub(in crate::app) struct SessionShellEffects {
    status: RwSignal<String>,
    error: RwSignal<Option<String>>,
}

impl SessionShellEffects {
    pub(in crate::app) fn new(status: RwSignal<String>, error: RwSignal<Option<String>>) -> Self {
        Self { status, error }
    }

    pub(in crate::app) fn status(self, message: impl Into<String>) {
        self.status.set(message.into());
    }

    pub(in crate::app) fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&JsValue::from_str(&message));
        self.error.set(Some(message));
    }
}
