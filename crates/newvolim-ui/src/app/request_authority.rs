//! One exact-key, latest-only authority for component-owned asynchronous work.

use leptos::prelude::*;
use web_sys::{AbortController, AbortSignal};

/// Copyable arena handle whose browser-only state remains pinned to the creating thread.
///
/// Leptos cleanup/effect closures are `Send + Sync` even in WASM builds. Storing the non-Send DOM
/// abort controller in `LocalStorage` keeps that contract on the handle without pretending the
/// controller itself is safe to access from another thread.
pub(super) struct RequestAuthority<K> {
    state: StoredValue<State<K>, LocalStorage>,
}

impl<K> Copy for RequestAuthority<K> {}

impl<K> Clone for RequestAuthority<K> {
    fn clone(&self) -> Self {
        *self
    }
}

struct State<K> {
    generation: u64,
    active: Option<(u64, K, AbortController)>,
}

pub(super) struct RequestTicket<K> {
    generation: u64,
    key: K,
    signal: AbortSignal,
}

impl<K: Clone + Eq + 'static> RequestAuthority<K> {
    pub(super) fn new() -> Self {
        Self {
            state: StoredValue::new_local(State {
                generation: 0,
                active: None,
            }),
        }
    }

    pub(super) fn issue(&self, key: K) -> Result<RequestTicket<K>, wasm_bindgen::JsValue> {
        let controller = AbortController::new()?;
        let signal = controller.signal();
        let mut generation = 0;
        self.state.update_value(|state| {
            if let Some((_, _, controller)) = state.active.take() {
                controller.abort();
            }
            state.generation = state.generation.wrapping_add(1).max(1);
            generation = state.generation;
            state.active = Some((generation, key.clone(), controller));
        });
        Ok(RequestTicket {
            generation,
            key,
            signal,
        })
    }

    pub(super) fn accepts(&self, ticket: &RequestTicket<K>) -> bool {
        !ticket.signal.aborted()
            && self.state.with_value(|state| {
                state.active.as_ref().is_some_and(|(generation, key, _)| {
                    *generation == ticket.generation && key == &ticket.key
                })
            })
    }

    pub(super) fn finish(&self, ticket: &RequestTicket<K>) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.state.update_value(|state| state.active = None);
        true
    }

    pub(super) fn retire(&self) {
        self.state.update_value(|state| {
            if let Some((_, _, controller)) = state.active.take() {
                controller.abort();
            }
        });
    }
}

impl<K> RequestTicket<K> {
    pub(super) fn signal(&self) -> &AbortSignal {
        &self.signal
    }
}
