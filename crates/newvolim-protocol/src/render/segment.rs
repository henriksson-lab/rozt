//! Canonical JSON contracts for scientific overlays and analysis.
//!
//! These types used to be independently declared in the server and browser.  Keeping both
//! transport directions here makes a field rename a compile error instead of a latent runtime
//! mismatch.

use crate::labels::label_map;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SegmentSeedRef {
    Fragment(u64),
    Voxel([u32; 3]),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapEdit {
    pub revision: u64,
    pub op: label_map::EditOp,
    pub segments: Vec<u64>,
    pub moved_fragments: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redoes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapStatus {
    pub present: bool,
    pub revision: u64,
    pub can_undo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_revision: Option<u64>,
    pub can_redo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_revision: Option<u64>,
    pub region_graph: bool,
    pub fragments: usize,
    pub storage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edit: Option<SegmentMapEdit>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMapEditResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentMergeRequest {
    pub expected_revision: u64,
    pub a: u64,
    pub b: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentUndoRequest {
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentSplitRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub segment: Option<u64>,
    pub seeds_a: Vec<SegmentSeedRef>,
    pub seeds_b: Vec<SegmentSeedRef>,
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentSplitResponse {
    pub edit: SegmentMapEdit,
    pub status: SegmentMapStatus,
    pub segment_a: u64,
    pub segment_b: u64,
    pub fragments_a: usize,
    pub fragments_b: usize,
    pub cut_edges: usize,
    pub unseeded: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentDetachRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub fragment: Option<u64>,
    #[serde(default)]
    pub point: Option<[u32; 3]>,
    #[serde(default)]
    pub t: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SegmentInfo {
    pub segment: u64,
    pub fragment_count: usize,
    pub fragments: Vec<u64>,
    pub truncated: bool,
    pub revision: u64,
}
