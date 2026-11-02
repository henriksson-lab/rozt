// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::{ChannelVolumeMode, ChannelWindow, SceneError};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChannelState {
    pub enabled: bool,
    pub color_srgb: [u8; 3],
    pub window: ChannelWindow,
    pub opacity: f32,
    #[serde(default)]
    pub inverted: bool,
    #[serde(default)]
    pub volume_mode: ChannelVolumeMode,
    /// Raw scalar value at which the shaded isosurface is extracted.
    #[serde(default)]
    pub isosurface_value: f32,
}

impl ChannelState {
    pub fn new(
        enabled: bool,
        color_srgb: [u8; 3],
        window: ChannelWindow,
        opacity: f32,
    ) -> Result<Self, SceneError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(SceneError::InvalidOpacity(opacity));
        }
        Ok(Self {
            enabled,
            color_srgb,
            window,
            opacity,
            inverted: false,
            volume_mode: ChannelVolumeMode::Volume,
            isosurface_value: ((window.start + window.end) * 0.5) as f32,
        })
    }
}
