// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use serde::{Deserialize, Serialize};

/// The rendering and interaction behaviour associated with a layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LayerKind {
    Image,
    Labels,
    Annotations,
    Detections,
}
