//! Bounded typed client for the dedicated RZC1 decode worker.

use futures::{channel::oneshot, lock::Mutex};
use js_sys::{Array, Float32Array, Reflect, Uint16Array, Uint32Array, Uint8Array};
use serde::Serialize;
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wasm_bindgen::{closure::Closure, JsCast, JsValue};

const WORKER_SCRIPT: &str = "/source-decode-worker.js";
// Browser evidence on the tracking fixture showed 1.2-1.9 MiB U8 replies taking 5-9 ms on the
// UI thread. Smaller orthogonal fragments remained below the 4 ms admission threshold.
pub(super) const WORKER_MIN_WIRE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SourceDecodeAuthority {
    pub nonce: u64,
    pub expected_chunks: usize,
    /// Exact serialized typed route body.  Echo equality prevents a result for an older stream,
    /// generation, source revision, cut, or crop from satisfying a newer request.
    pub request: String,
}

struct WorkerReply {
    scalar: u32,
    chunks: Array,
    wire_bytes: usize,
}

struct DecodeWorkerClient {
    worker: web_sys::Worker,
    module_url: String,
    pending: Rc<RefCell<HashMap<String, oneshot::Sender<Result<WorkerReply, String>>>>>,
    /// One transferred reply at a time bounds detached buffers and the final JS -> Wasm copy.
    gate: Mutex<()>,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

impl DecodeWorkerClient {
    fn new() -> Result<Rc<Self>, String> {
        let document = web_sys::window()
            .and_then(|window| window.document())
            .ok_or("decode worker requires a browser document")?;
        let module_url = document
            .query_selector("link[rel='modulepreload']")
            .map_err(js_error)?
            .and_then(|element| element.get_attribute("href"))
            .ok_or("decode worker could not discover the generated Wasm module")?;
        let worker = web_sys::Worker::new(WORKER_SCRIPT).map_err(js_error)?;
        let pending = Rc::new(RefCell::new(HashMap::<
            String,
            oneshot::Sender<Result<WorkerReply, String>>,
        >::new()));
        let receiving = pending.clone();
        let on_message = Closure::wrap(Box::new(move |event: web_sys::MessageEvent| {
            let data = event.data();
            let authority = Reflect::get(&data, &"authority".into())
                .ok()
                .and_then(|value| value.as_string());
            let Some(authority) = authority else { return };
            let Some(sender) = receiving.borrow_mut().remove(&authority) else {
                return;
            };
            let kind = Reflect::get(&data, &"kind".into())
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default();
            let reply = if kind == "ready" {
                let scalar = Reflect::get(&data, &"scalar".into())
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0) as u32;
                let chunks = Reflect::get(&data, &"chunks".into())
                    .map(|value| Array::from(&value))
                    .unwrap_or_else(|_| Array::new());
                let wire_bytes = Reflect::get(&data, &"wireBytes".into())
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0) as usize;
                Ok(WorkerReply {
                    scalar,
                    chunks,
                    wire_bytes,
                })
            } else {
                Err(Reflect::get(&data, &"message".into())
                    .ok()
                    .and_then(|value| value.as_string())
                    .unwrap_or_else(|| "decode worker failed without a message".to_owned()))
            };
            let _ = sender.send(reply);
        }) as Box<dyn FnMut(_)>);
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let client = Rc::new(Self {
            worker,
            module_url,
            pending,
            gate: Mutex::new(()),
            _on_message: on_message,
        });
        Ok(client)
    }

    async fn decode(
        &self,
        buffer: js_sys::ArrayBuffer,
        authority: SourceDecodeAuthority,
    ) -> Result<(Vec<newvolim_protocol::SourceChunkValues>, usize), String> {
        let _admission = self.gate.lock().await;
        let authority_json = serde_json::to_string(&authority)
            .map_err(|error| format!("decode authority could not be serialized: {error}"))?;
        let command = js_sys::Object::new();
        Reflect::set(&command, &"kind".into(), &"decode".into()).map_err(js_error)?;
        Reflect::set(
            &command,
            &"moduleUrl".into(),
            &self.module_url.clone().into(),
        )
        .map_err(js_error)?;
        Reflect::set(
            &command,
            &"authority".into(),
            &authority_json.clone().into(),
        )
        .map_err(js_error)?;
        Reflect::set(
            &command,
            &"expected".into(),
            &(authority.expected_chunks as u32).into(),
        )
        .map_err(js_error)?;
        Reflect::set(&command, &"buffer".into(), &buffer).map_err(js_error)?;
        let transfer = Array::new();
        transfer.push(&buffer);
        let (sender, receiver) = oneshot::channel();
        self.pending
            .borrow_mut()
            .insert(authority_json.clone(), sender);
        if let Err(error) = self.worker.post_message_with_transfer(&command, &transfer) {
            self.pending.borrow_mut().remove(&authority_json);
            return Err(js_error(error));
        }
        let reply = receiver
            .await
            .map_err(|_| "decode worker reply channel closed".to_owned())??;
        if authority_json != serde_json::to_string(&authority).unwrap_or_default() {
            return Err("decode worker authority changed while awaiting reply".to_owned());
        }
        let chunks = decode_transferred_chunks(reply.scalar, &reply.chunks)?;
        if chunks.len() != authority.expected_chunks {
            return Err(format!(
                "decode worker returned {} chunks, expected {}",
                chunks.len(),
                authority.expected_chunks
            ));
        }
        Ok((chunks, reply.wire_bytes))
    }
}

thread_local! {
    static CLIENT: RefCell<Option<Result<Rc<DecodeWorkerClient>, String>>> = const { RefCell::new(None) };
}

pub(super) async fn decode_in_worker(
    buffer: js_sys::ArrayBuffer,
    authority: SourceDecodeAuthority,
) -> Result<(Vec<newvolim_protocol::SourceChunkValues>, usize), String> {
    let client = CLIENT.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.get_or_insert_with(DecodeWorkerClient::new).clone()
    })?;
    client.decode(buffer, authority).await
}

/// Acceptance/debug switch installed with `Page.addScriptToEvaluateOnNewDocument`:
/// `window.__ROZT_DISABLE_DECODE_WORKER = true`.
pub(super) fn worker_decode_enabled() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    !Reflect::get(window.as_ref(), &"__ROZT_DISABLE_DECODE_WORKER".into())
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn decode_transferred_chunks(
    scalar: u32,
    chunks: &Array,
) -> Result<Vec<newvolim_protocol::SourceChunkValues>, String> {
    chunks
        .iter()
        .map(|chunk| match scalar {
            1 => Ok(newvolim_protocol::SourceChunkValues::U8(
                Uint8Array::new(&chunk).to_vec(),
            )),
            2 => Ok(newvolim_protocol::SourceChunkValues::U16(
                Uint16Array::new(&chunk).to_vec(),
            )),
            3 => Ok(newvolim_protocol::SourceChunkValues::U32(
                Uint32Array::new(&chunk).to_vec(),
            )),
            4 => Ok(newvolim_protocol::SourceChunkValues::F32(
                Float32Array::new(&chunk).to_vec(),
            )),
            _ => Err(format!(
                "decode worker returned unknown scalar tag {scalar}"
            )),
        })
        .collect()
}

fn js_error(error: JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| format!("decode worker browser error: {error:?}"))
}
