// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::{LabelPaletteEntry, SceneError};
use serde::{Deserialize, Serialize};

/// A deterministic sparse label palette. Unlisted values are transparent, avoiding accidental
/// pseudo-colouring of segmentation IDs that were not intentionally configured.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct LabelPalette {
    pub(super) entries: Vec<LabelPaletteEntry>,
}

impl LabelPalette {
    pub fn new(entries: Vec<LabelPaletteEntry>) -> Result<Self, SceneError> {
        let mut seen = std::collections::HashSet::new();
        for entry in &entries {
            if !seen.insert(entry.value) {
                return Err(SceneError::DuplicateLabelValue(entry.value));
            }
        }
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[LabelPaletteEntry] {
        &self.entries
    }

    pub fn color_for(&self, value: u32) -> Option<LabelPaletteEntry> {
        self.entries
            .iter()
            .copied()
            .find(|entry| entry.value == value)
    }

    /// Renderer-ready straight-alpha sRGB. Sparse palettes intentionally make unknown label
    /// values transparent; this avoids assigning an accidental colour to newly encountered
    /// segmentation IDs while preserving exact configured opacity.
    pub fn rgba_srgb_for(&self, value: u32) -> [u8; 4] {
        let Some(entry) = self.color_for(value) else {
            return [0, 0, 0, 0];
        };
        let alpha = (entry.opacity * 255.0).round() as u8;
        [
            entry.color_srgb[0],
            entry.color_srgb[1],
            entry.color_srgb[2],
            alpha,
        ]
    }
}
