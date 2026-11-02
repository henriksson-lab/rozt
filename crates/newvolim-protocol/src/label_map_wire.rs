//! Storage-neutral label identity wire types used when graph algorithms are not compiled in.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
};

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DomainId(String);

impl DomainId {
    pub fn new(value: impl Into<String>) -> Result<Self, LabelMapWireError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 255
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        valid
            .then_some(Self(value))
            .ok_or(LabelMapWireError("invalid identity domain"))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DomainId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdScope {
    Dataset,
    Timepoint,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IdentityDomain {
    pub role: String,
    pub scope: IdScope,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedId {
    pub local_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timepoint: Option<u32>,
}
impl ScopedId {
    pub fn dataset(local_id: u64) -> Self {
        Self {
            local_id,
            timepoint: None,
        }
    }
    pub fn at_time(timepoint: u32, local_id: u64) -> Self {
        Self {
            local_id,
            timepoint: Some(timepoint),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityKey {
    pub domain: DomainId,
    #[serde(flatten)]
    pub id: ScopedId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Partition,
    Column,
    GraphComponent,
    Lookup,
    Identity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmappedBehavior {
    Identity,
    Zero,
    Missing,
}
fn default_unmapped() -> UnmappedBehavior {
    UnmappedBehavior::Missing
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RelationDescriptor {
    pub name: String,
    pub kind: RelationKind,
    pub from: DomainId,
    pub to: DomainId,
    #[serde(default)]
    pub editable: bool,
    #[serde(default = "default_unmapped")]
    pub unmapped: UnmappedBehavior,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub parameters: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct IdentityGraphMetadata {
    pub version: u32,
    pub stored_domain: DomainId,
    pub default_display_domain: DomainId,
    pub domains: BTreeMap<DomainId, IdentityDomain>,
    pub relations: Vec<RelationDescriptor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelationPath {
    pub source: DomainId,
    pub target: DomainId,
    pub relations: Vec<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationGeneration {
    pub relation: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Generation(pub Vec<RelationGeneration>);

#[derive(Clone, Debug)]
pub struct IdentityGraph {
    metadata: IdentityGraphMetadata,
}
impl IdentityGraph {
    pub fn new(metadata: IdentityGraphMetadata) -> Result<Self, LabelMapWireError> {
        Ok(Self { metadata })
    }
    pub fn path(
        &self,
        source: &DomainId,
        target: &DomainId,
    ) -> Result<RelationPath, LabelMapWireError> {
        if source == target {
            return Ok(RelationPath {
                source: source.clone(),
                target: target.clone(),
                relations: Vec::new(),
            });
        }
        let mut queue = VecDeque::from([(source.clone(), Vec::new())]);
        let mut seen = std::collections::BTreeSet::from([source.clone()]);
        while let Some((domain, path)) = queue.pop_front() {
            for (index, relation) in self
                .metadata
                .relations
                .iter()
                .enumerate()
                .filter(|(_, relation)| relation.from == domain)
            {
                let mut next = path.clone();
                next.push(index);
                if &relation.to == target {
                    return Ok(RelationPath {
                        source: source.clone(),
                        target: target.clone(),
                        relations: next,
                    });
                }
                if seen.insert(relation.to.clone()) {
                    queue.push_back((relation.to.clone(), next));
                }
            }
        }
        Err(LabelMapWireError("identity domains are not connected"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditOp {
    Merge,
    Assign,
    Undo,
    Redo,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
pub enum TrackingEditOperation {
    Link {
        from: ScopedId,
        to: ScopedId,
        kind: u8,
    },
    Unlink {
        from: ScopedId,
        to: ScopedId,
    },
    AssignTrack {
        detection: ScopedId,
        track_id: u64,
    },
    AssignLineage {
        track_id: u64,
        lineage_id: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackingEdit {
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    pub operation: TrackingEditOperation,
}

#[derive(Clone, Copy, Debug)]
pub struct LabelMapWireError(&'static str);
impl fmt::Display for LabelMapWireError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.0)
    }
}
impl std::error::Error for LabelMapWireError {}
