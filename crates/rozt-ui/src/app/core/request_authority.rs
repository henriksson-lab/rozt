//! One exact-key, latest-only authority for component-owned asynchronous work.
//! Shared by feature services and views.

use crate::latest_request::{LatestRequestAuthority, LatestRequestTicket};
use leptos::prelude::*;
use web_sys::{AbortController, AbortSignal};

/// Copyable arena handle whose browser-only state remains pinned to the creating thread.
///
/// Leptos cleanup/effect closures are `Send + Sync` even in WASM builds. Storing the non-Send DOM
/// abort controller in `LocalStorage` keeps that contract on the handle without pretending the
/// controller itself is safe to access from another thread.
pub(in crate::app) struct RequestAuthority<K> {
    state: StoredValue<State<K>, LocalStorage>,
}

impl<K> Copy for RequestAuthority<K> {}

impl<K> Clone for RequestAuthority<K> {
    fn clone(&self) -> Self {
        *self
    }
}

struct State<K> {
    requests: LatestRequestAuthority<K>,
    controller: Option<AbortController>,
}

pub(in crate::app) struct RequestTicket<K> {
    request: LatestRequestTicket<K>,
    signal: AbortSignal,
}

impl<K: Clone + Eq + 'static> RequestAuthority<K> {
    pub(in crate::app) fn new() -> Self {
        Self {
            state: StoredValue::new_local(State {
                requests: LatestRequestAuthority::default(),
                controller: None,
            }),
        }
    }

    pub(in crate::app) fn issue(&self, key: K) -> Result<RequestTicket<K>, wasm_bindgen::JsValue> {
        let controller = AbortController::new()?;
        let signal = controller.signal();
        let mut request = None;
        self.state.update_value(|state| {
            if let Some(controller) = state.controller.take() {
                controller.abort();
            }
            request = Some(state.requests.issue(key));
            state.controller = Some(controller);
        });
        Ok(RequestTicket {
            request: request.expect("request is assigned during state update"),
            signal,
        })
    }

    pub(in crate::app) fn accepts(&self, ticket: &RequestTicket<K>) -> bool {
        !ticket.signal.aborted()
            && self
                .state
                .with_value(|state| state.requests.accepts(&ticket.request))
    }

    pub(in crate::app) fn finish(&self, ticket: &RequestTicket<K>) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.state.update_value(|state| {
            state.requests.finish(&ticket.request);
            state.controller = None;
        });
        true
    }

    pub(in crate::app) fn retire(&self) {
        self.state.update_value(|state| {
            if let Some(controller) = state.controller.take() {
                controller.abort();
            }
            state.requests.cancel();
        });
    }
}

impl<K> RequestTicket<K> {
    pub(in crate::app) fn signal(&self) -> &AbortSignal {
        &self.signal
    }
}
