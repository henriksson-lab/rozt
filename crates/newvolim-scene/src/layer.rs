// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use crate::{ChannelState, LabelPalette, LayerId, LayerKind, LayerTransform};
use serde::{Deserialize, Serialize};

/// One independently transformable item in a session.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    pub kind: LayerKind,
    pub visible: bool,
    pub transform: LayerTransform,
    pub channels: Vec<ChannelState>,
    #[serde(default)]
    pub label_palette: Option<LabelPalette>,
}

impl Layer {
    pub fn image(
        id: LayerId,
        name: impl Into<String>,
        transform: LayerTransform,
        channels: Vec<ChannelState>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            kind: LayerKind::Image,
            visible: true,
            transform,
            channels,
            label_palette: None,
        }
    }

    pub fn labels(
        id: LayerId,
        name: impl Into<String>,
        transform: LayerTransform,
        palette: LabelPalette,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            kind: LayerKind::Labels,
            visible: true,
            transform,
            channels: Vec::new(),
            label_palette: Some(palette),
        }
    }
}
