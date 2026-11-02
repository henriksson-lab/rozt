// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use serde::{Deserialize, Serialize};

/// Transfer-function state for one image channel.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelVolumeMode {
    #[default]
    Volume,
    Isosurface,
}
