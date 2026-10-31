//! Framework adapter for the message types owned by `WebSocketRouteContract`.

use axum::extract::ws::{Message, WebSocket};
use newvolim_api_contracts::WebSocketRouteContract;
use serde::{de::DeserializeOwned, Serialize};

pub(super) enum InboundWebSocket<Text, Binary> {
    Text(Text),
    Binary(Binary),
    Closed,
    Control,
}

pub(super) trait BinaryWebSocketDecode: Sized {
    fn decode_websocket(bytes: &[u8]) -> Result<Self, String>;
}

pub(super) trait BinaryWebSocketEncode {
    fn encode_websocket(&self) -> Result<Vec<u8>, String>;
}

impl BinaryWebSocketDecode for newvolim_protocol::FrameSocketBinaryCommand {
    fn decode_websocket(bytes: &[u8]) -> Result<Self, String> {
        Self::decode(bytes)
    }
}

impl BinaryWebSocketEncode for newvolim_protocol::BinaryVolumeFrame {
    fn encode_websocket(&self) -> Result<Vec<u8>, String> {
        self.encode()
    }
}

impl BinaryWebSocketDecode for newvolim_protocol::NoParameters {
    fn decode_websocket(_: &[u8]) -> Result<Self, String> {
        Err("this WebSocket does not accept binary messages".into())
    }
}

impl BinaryWebSocketEncode for newvolim_protocol::NoParameters {
    fn encode_websocket(&self) -> Result<Vec<u8>, String> {
        Err("this WebSocket does not emit binary messages".into())
    }
}

pub(super) async fn receive_ws<R>(
    socket: &mut WebSocket,
    max_text_bytes: usize,
) -> Option<Result<InboundWebSocket<R::ClientTextMessage, R::ClientBinaryMessage>, String>>
where
    R: WebSocketRouteContract,
    R::ClientTextMessage: DeserializeOwned,
    R::ClientBinaryMessage: BinaryWebSocketDecode,
{
    let message = match socket.recv().await? {
        Ok(message) => message,
        Err(error) => return Some(Err(error.to_string())),
    };
    Some(match message {
        Message::Text(text) if text.len() > max_text_bytes => Err(format!(
            "WebSocket text message is {} bytes; limit is {max_text_bytes}",
            text.len()
        )),
        Message::Text(text) => serde_json::from_str(&text)
            .map(InboundWebSocket::Text)
            .map_err(|error| error.to_string()),
        Message::Binary(bytes) => {
            R::ClientBinaryMessage::decode_websocket(&bytes).map(InboundWebSocket::Binary)
        }
        Message::Close(_) => Ok(InboundWebSocket::Closed),
        Message::Ping(_) | Message::Pong(_) => Ok(InboundWebSocket::Control),
    })
}

pub(super) async fn send_ws_text<R>(
    socket: &mut WebSocket,
    message: &R::ServerTextMessage,
) -> Result<(), axum::Error>
where
    R: WebSocketRouteContract,
    R::ServerTextMessage: Serialize,
{
    let text = serde_json::to_string(message).map_err(axum::Error::new)?;
    socket.send(Message::Text(text.into())).await
}

pub(super) async fn send_ws_binary<R>(
    socket: &mut WebSocket,
    message: &R::ServerBinaryMessage,
) -> Result<(), axum::Error>
where
    R: WebSocketRouteContract,
    R::ServerBinaryMessage: BinaryWebSocketEncode,
{
    let bytes = message.encode_websocket().map_err(|message| {
        axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        ))
    })?;
    socket.send(Message::Binary(bytes.into())).await
}
