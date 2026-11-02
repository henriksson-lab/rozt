//! Bounds applied before untrusted requests reach application or storage services.

pub(crate) const MAX_FRAME_PIXELS: u64 = newvolim_protocol::MAX_VOLUME_FRAME_PIXELS;
pub(crate) const MAX_SOCKET_REQUEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_ZARR_ASSET_BYTES: u64 = 16 * 1024 * 1024;
