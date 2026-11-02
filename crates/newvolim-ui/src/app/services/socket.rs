//! Browser WebSocket transport state shared by render and job streams.

use wasm_bindgen::{closure::Closure, JsValue};

pub(in crate::app) struct Socket {
    pub(in crate::app) ws: web_sys::WebSocket,
    pub(in crate::app) open: bool,
    pub(in crate::app) queued_binary: Vec<Vec<u8>>,
    pub(in crate::app) _closures: Vec<Closure<dyn FnMut(JsValue)>>,
}
