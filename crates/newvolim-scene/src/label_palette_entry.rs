// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::SceneError;
use serde::{Deserialize, Serialize};

/// One semantic label's display intent. Label `0` is conventionally background, but the palette
/// makes its opacity explicit rather than relying on a renderer-specific special case.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct LabelPaletteEntry {
    pub value: u32,
    pub color_srgb: [u8; 3],
    pub opacity: f32,
}

impl LabelPaletteEntry {
    pub fn new(value: u32, color_srgb: [u8; 3], opacity: f32) -> Result<Self, SceneError> {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(SceneError::InvalidOpacity(opacity));
        }
        Ok(Self {
            value,
            color_srgb,
            opacity,
        })
    }
}
