//! Bounds applied before untrusted requests reach application or storage services.

pub(crate) const MAX_FRAME_PIXELS: u64 = newvolim_protocol::MAX_VOLUME_FRAME_PIXELS;
pub(crate) const MAX_SOCKET_REQUEST_BYTES: usize = 64 * 1024;
/// Render-socket messages: a set-volume-scene message carries every source authority and the
/// scene's channel and layer states, ~1 KiB per image instance (a 76-instance whole-organ view
/// exceeded the general 64 KiB bound and its 3D scene was never installed).
pub(crate) const MAX_RENDER_SOCKET_REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_ZARR_ASSET_BYTES: u64 = 16 * 1024 * 1024;
