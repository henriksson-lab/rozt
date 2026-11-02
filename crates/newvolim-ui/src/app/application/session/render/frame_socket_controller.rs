use super::super::{
    requests::WorkspaceRequestController, shell_controller::SessionShellController,
};
use crate::app::core::workspace_request::WorkspaceRequestIdentity;
use crate::app::services::{render_store::RenderStore, socket::Socket};
use crate::transport::render::frames_socket_url;
use leptos::task::spawn_local;
use newvolim_protocol::{BinaryVolumeFrame, FrameSocketControlReply};
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::prelude::*;

#[derive(Clone)]
pub(super) struct FrameSocketPresentationPort {
    reply: Rc<dyn Fn(FrameSocketControlReply)>,
    frame: Rc<dyn Fn(BinaryVolumeFrame)>,
    reconnect: Rc<dyn Fn()>,
    busy_changed: Rc<dyn Fn()>,
}

impl FrameSocketPresentationPort {
    pub(super) fn new(
        reply: impl Fn(FrameSocketControlReply) + 'static,
        frame: impl Fn(BinaryVolumeFrame) + 'static,
        reconnect: impl Fn() + 'static,
        busy_changed: impl Fn() + 'static,
    ) -> Self {
        Self {
            reply: Rc::new(reply),
            frame: Rc::new(frame),
            reconnect: Rc::new(reconnect),
            busy_changed: Rc::new(busy_changed),
        }
    }
}

/// Owns frame-socket generations, callback lifetime, queued writes and reconnect scheduling.
pub(super) struct FrameSocketController;

impl FrameSocketController {
    pub(super) fn open(
        origin: &str,
        identity: WorkspaceRequestIdentity,
        requests: WorkspaceRequestController,
        render: RenderStore,
        shell: SessionShellController,
        presentation: FrameSocketPresentationPort,
    ) -> Result<(), String> {
        let generation = render.transport().begin_session();
        render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
        let url = frames_socket_url(origin);
        let ws = web_sys::WebSocket::new(&url)
            .map_err(|error| format!("frame socket {url}: {error:?}"))?;
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued_binary: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();

        let on_open = {
            let socket = socket.clone();
            let identity = identity.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
                if render.transport().generation() != generation || !requests.accepts(&identity) {
                    return;
                }
                socket.borrow_mut().open = true;
                let queued = std::mem::take(&mut socket.borrow_mut().queued_binary);
                for bytes in queued {
                    let _ = socket.borrow().ws.send_with_u8_array(&bytes);
                }
            })
        };
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);

        let message_identity = identity.clone();
        let message_port = presentation.clone();
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if render.transport().generation() != generation || !requests.accepts(&message_identity)
            {
                return;
            }
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            let data = event.data();
            if let Some(text) = data.as_string() {
                match crate::transport::core::decode_websocket_text::<
                    newvolim_api_contracts::endpoints::FrameSocket,
                >(&text)
                {
                    Ok(reply) => (message_port.reply)(reply),
                    Err(error) => shell.fail(format!("frame socket sent invalid JSON: {error}")),
                }
            } else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
                let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                match crate::transport::core::decode_websocket_binary::<
                    newvolim_api_contracts::endpoints::FrameSocket,
                >(&bytes)
                {
                    Ok(frame) => (message_port.frame)(frame),
                    Err(error) => {
                        shell.fail(format!("frame socket sent invalid binary data: {error}"))
                    }
                }
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);

        let close_identity = identity.clone();
        let close_port = presentation.clone();
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if render.transport().generation() != generation {
                return;
            }
            render.apply(crate::app::services::render_store::RenderCommand::SocketDetached);
            render.apply(crate::app::services::render_store::RenderCommand::SocketSceneCleared);
            render.apply(crate::app::services::render_store::RenderCommand::LifecycleReset);
            render.apply(crate::app::services::render_store::RenderCommand::BrowserRequestFinished);
            render
                .apply(crate::app::services::render_store::RenderCommand::RequestTrackingFinished);
            render.apply(
                crate::app::services::render_store::RenderCommand::PresentedRequestAdvanced(0),
            );
            if !requests.accepts(&close_identity) {
                return;
            }
            (close_port.busy_changed)();
            shell.status("Frame socket closed; reconnecting…");
            let reconnect_identity = close_identity.clone();
            let reconnect_port = close_port.clone();
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(750).await;
                if render.transport().generation() == generation
                    && requests.accepts(&reconnect_identity)
                {
                    (reconnect_port.reconnect)();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);

        let error_identity = identity;
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if render.transport().generation() == generation && requests.accepts(&error_identity) {
                shell.status("Frame socket error; reconnecting…");
            }
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        closures.push(on_error);

        socket.borrow_mut()._closures = closures;
        render.apply(crate::app::services::render_store::RenderCommand::SocketAttached(socket));
        Ok(())
    }
}
