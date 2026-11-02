use newvolim_protocol::{SourceIdentity, Xyz};
use serde::{Deserialize, Serialize};

/// One chunk the client must fetch: enough for the server to read it.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkRequest {
    pub layer_id: u64,
    pub source: SourceIdentity,
    pub level: u32,
    pub source_index: u32,
    /// Source scalar contract: 0 = unsigned word, 1 = IEEE float32. It is part of cache identity
    /// so a source revision can never be reinterpreted through a different decoder.
    #[serde(default)]
    pub scalar_encoding: u32,
    pub ordinal: u32,
    pub chunk_index: u32,
    /// The chunk's grid coordinate, which is what the server's chunk planner takes.
    pub chunk_xyz: Xyz<u32>,
}

/// What one absorption of the shader's request buffer decided.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StepOutcome {
    /// No channel missed anything: the last frame is final.
    Complete,
    /// At least one channel planned more chunks; fetch what [`crate::client::ClientResidency::missing_chunks`]
    /// lists and dispatch again.
    Planned,
    /// A channel's working set does not fit the four pages at this level; replan coarser.
    ExceedsPortableBound { required_pages: usize },
}

/// Every layer one level coarser where it can be; `None` when none can.
pub fn coarser_levels(levels: &[u32], level_counts: &[usize]) -> Option<Vec<u32>> {
    let mut changed = false;
    let coarser = levels
        .iter()
        .zip(level_counts)
        .map(|(&level, &count)| {
            if (level as usize + 1) < count {
                changed = true;
                level + 1
            } else {
                level
            }
        })
        .collect();
    changed.then_some(coarser)
}
