//! Desktop IPC representation of renderer-owned binary attachments.
//!
//! The portable renderer returns owned bytes. This Tauri edge is the only owner of the legacy
//! Base64/data-URL JSON contract consumed by the CSR webview.

use base64::{engine::general_purpose::STANDARD, Engine};
use newvolim_portable::render::model::{BinaryFrameAttachments, BinaryOrthogonalAttachments};
use newvolim_render::{FrameProgress, RenderTarget};
use serde::Serialize;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FramePayload {
    pub(crate) mime_type: &'static str,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) target: RenderTarget,
    pub(crate) progress: FrameProgress,
    pub(crate) data_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ray_distance_pfm_base64: Option<String>,
}

impl FramePayload {
    pub(crate) fn png(width: u32, height: u32, png: Vec<u8>) -> Self {
        BinaryFrameAttachments::png(width, height, png).into()
    }

    pub(crate) fn palace_attachments(
        attachments: palace_png::FrameAttachments,
    ) -> Result<Self, String> {
        BinaryFrameAttachments::palace_attachments(attachments).map(Into::into)
    }

    pub(crate) fn portable_frame_attachments(
        attachments: palace_core::gpu::PortableFrameAttachments,
    ) -> Result<Self, String> {
        BinaryFrameAttachments::portable_frame_attachments(attachments).map(Into::into)
    }
}

impl From<BinaryFrameAttachments> for FramePayload {
    fn from(frame: BinaryFrameAttachments) -> Self {
        let mime_type = frame.codec.mime_type();
        let mut data_url = String::with_capacity(
            "data:;base64,".len() + mime_type.len() + frame.color.len().div_ceil(3) * 4,
        );
        data_url.push_str("data:");
        data_url.push_str(mime_type);
        data_url.push_str(";base64,");
        STANDARD.encode_string(&frame.color, &mut data_url);
        Self {
            mime_type,
            width: frame.width,
            height: frame.height,
            target: frame.target,
            progress: frame.progress,
            data_url,
            ray_distance_pfm_base64: frame.ray_distance_pfm.map(|depth| STANDARD.encode(depth)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OrthogonalPayload {
    pub(crate) xy: FramePayload,
    pub(crate) xz: FramePayload,
    pub(crate) yz: FramePayload,
    pub(crate) aspect_ratios: [f64; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) viewport_origin_xyz: Option<[u64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) viewport_dimensions_xyz: Option<[u32; 3]>,
}

impl From<BinaryOrthogonalAttachments> for OrthogonalPayload {
    fn from(payload: BinaryOrthogonalAttachments) -> Self {
        Self {
            xy: payload.xy.into(),
            xz: payload.xz.into(),
            yz: payload.yz.into(),
            aspect_ratios: payload.aspect_ratios,
            viewport_origin_xyz: payload.viewport_origin_xyz,
            viewport_dimensions_xyz: payload.viewport_dimensions_xyz,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_edge_preserves_legacy_json_without_copying_in_portable() {
        let raw = BinaryFrameAttachments::png(2, 1, vec![137, 80, 78, 71]);
        assert_eq!(raw.color.capacity(), raw.color.len());
        let payload = FramePayload::from(raw);
        assert_eq!(payload.data_url, "data:image/png;base64,iVBORw==");
        let value = serde_json::to_value(payload).unwrap();
        assert_eq!(value["mimeType"], "image/png");
        assert!(value.get("rayDistancePfmBase64").is_none());
    }
}
