//! Marker and trail-segment data models owned by the renderer.

/// One marker: where, how big and what colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerPoint {
    /// Palace-local physical ZYX position (level-zero voxel × level-zero spacing).
    pub position_zyx: [f32; 3],
    /// Physical sphere radius, or `0` for a marker of constant screen size.
    pub radius_world: f32,
    /// Minimum on-screen radius in frame pixels (the whole radius when `radius_world` is 0).
    pub radius_pixels: f32,
    pub rgba: [u8; 4],
}

/// How many of one overlay's matching objects a marker set carries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarkerLayerStats {
    /// Objects matching the overlay's filters (before decimation).
    pub total: u64,
    /// Objects actually carried (after deterministic decimation).
    pub shown: u64,
}

/// One straight piece of a track trail between two detections.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerSegment {
    /// Palace-local physical ZYX end points, like [`MarkerPoint::position_zyx`].
    pub from_zyx: [f32; 3],
    pub to_zyx: [f32; 3],
    /// Line width in frame pixels.
    pub width_pixels: f32,
    /// Colour; alpha fades the line over whatever lies behind it.
    pub rgba: [u8; 4],
}
