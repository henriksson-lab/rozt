use crate::app::services::browser_clipboard::{
    read_view_position_text, write_browser_clipboard, write_legacy_browser_clipboard,
    ClipboardViewPosition,
};

pub(super) enum ClipboardWrite {
    Browser,
    Legacy,
}

/// Owns browser clipboard transport and the stable one-line view-position wire format.
pub(super) struct ViewClipboardController;

impl ViewClipboardController {
    pub(super) async fn write(position: &ClipboardViewPosition) -> Result<ClipboardWrite, String> {
        let text = serde_json::to_string(position)
            .map_err(|error| format!("could not encode the view position: {error}"))?;
        if write_browser_clipboard(&text).await.is_ok() {
            return Ok(ClipboardWrite::Browser);
        }
        write_legacy_browser_clipboard(&text).map(|()| ClipboardWrite::Legacy)
    }

    pub(super) async fn read() -> Result<Option<ClipboardViewPosition>, String> {
        let Some(text) = read_view_position_text()
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        serde_json::from_str(text.trim())
            .map(Some)
            .map_err(|error| format!("Invalid ROZT view JSON: {error}"))
    }
}
