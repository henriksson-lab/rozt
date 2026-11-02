// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use serde::{Deserialize, Serialize};

/// Stable identifier for a layer within one viewing session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct LayerId(pub u64);

/// A physical coordinate or physical per-axis extent, in `[x, y, z]` order.
pub type PhysicalVec3 = [f64; 3];

/// Stable identifier for an annotation within a session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct AnnotationId(pub u64);
